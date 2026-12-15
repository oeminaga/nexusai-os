//! Safety link service (2026-11-21, feature `safety-link`): the kernel glue
//! around the pure host link model (`safety_host`).
//!
//! Design: `docs/superpowers/specs/2026-11-21-safety-host-link-design.md`;
//! system design `2026-11-17-icu-monitor-safety-architecture-design.md` 5.6.
//! The safety MCU owns acquisition and the alarms (IEC 62304 Class C); this
//! processor shows what the MCU says and reports back what it drew.  Nothing
//! in this file decides an alarm.
//!
//! What this adds to the leaf: the lock, the transport, the kernel's
//! HMAC-SHA-256 and RNG as the link `Platform`, publishing the MCU's
//! numerics to the vitals bus as `Origin::Device`, the audit rows
//! (`AuditAction::SafetyLink`), and `safety status`.
//!
//! Where it runs: `tick()` is called from `svc::service_pump` before the
//! idle-plan return, so the main loop, the MicroPython VM hook, GUI idle
//! waits and the LLM per-layer callback all drive it.  Core 0 only (the pump
//! refuses other cores; SP1).  The MCU's host watch needs a heartbeat inside
//! 500 ms, so a core-0 stretch that pumps nothing for longer raises the
//! MCU's display-failure alarm; a dedicated core is the planned fix
//! (availability, not a safety claim: the MCU alarms either way).
//!
//! Locks: `tick` only ever `try_lock`s (it can run nested inside anything
//! that pumps).  Order where both are held: this service, then
//! `vitals::VITALS`.  The NXUI engine calls `view_snapshot` BEFORE it takes
//! `VITALS`.  No filesystem I/O from `tick`: the vitals catalog is loaded by
//! whoever opens a monitoring window or runs a `vitals` / `safety` verb, and
//! numerics are simply not published before that.
//!
//! Transport and key: only the QEMU bench has either (`safety-link-qemu`:
//! second PL011 + the emulator's all-zero key).  Every other build keeps the
//! link down and says why.  The board's SPI transport and key provisioning
//! (`keystore`, `KEY_CEREMONY.md`) are later slices.

use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use hmac::{Hmac, Mac};
use sha2::Sha256;
use spin::Mutex;

use nxsafe_link::auth::Platform;
use nxsafe_link::endpoint::{Identity, LinkState};
use nxsafe_link::frame::MAX_FRAME;
use nxsafe_link::generated::{CATALOG_DIGEST, TABLE};
use nxsafe_link::msg::{PART_NONE, QUALITY_LEAD_OFF, QUALITY_OK, QUALITY_STALE};
use nxsafe_link::table::Kind;

use super::audit::{audit_log, AuditAction, AuditResult};
use super::safety_host::{DeviceView, HostEvent, HostLink, RenderReport};
use super::safety_stream::Deframer;
use super::vitals_bus::{Origin, Quality};

// A known key must never reach a board (HIPAA 164.312(d), IEC 81001-5-1).
// Every board bundle is listed, not only the RK3588 SoC: the Raspberry Pi,
// AM62x and Ventuno Q profiles do not pull `soc-rk3588` (final review I2).
// Add a new board feature here when one is added to Cargo.toml.
#[cfg(all(
    feature = "safety-link-qemu",
    any(
        feature = "soc-rk3588",
        feature = "board-orangepi-5b",
        feature = "board-orangepi-ai-station",
        feature = "board-orangepi-5-ultra",
        feature = "board-orangepi-5-plus",
        feature = "board-raspberry-pi",
        feature = "board-arduino-ventuno-q",
        feature = "board-ti-am62x",
        feature = "board-local-llm"
    )
))]
compile_error!(
    "safety-link-qemu is the QEMU bench (all-zero link key, virt's second PL011); \
     it must not be built for a board"
);

/// Bytes taken from the transport per tick: a bound on pump time, far above
/// the link's traffic (a few kB/s).
const RX_BUDGET: usize = 16 * 1024;
/// At most one `lost` audit row per this long.
const LOST_AUDIT_MS: u64 = 1000;

struct KernelPlatform;

impl Platform for KernelPlatform {
    fn hmac_sha256(&self, key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
        let mut out = [0u8; 32];
        // HMAC accepts any key length; the error arm cannot be taken.
        if let Ok(mut mac) = <Hmac<Sha256> as Mac>::new_from_slice(key) {
            for part in parts {
                mac.update(part);
            }
            out.copy_from_slice(&mac.finalize().into_bytes());
        }
        out
    }

    fn nonce(&mut self) -> [u8; 16] {
        let mut n = [0u8; 16];
        super::rng::getrandom(&mut n);
        n
    }
}

/// The device key, when this build has one.
fn device_key() -> Option<[u8; 32]> {
    #[cfg(feature = "safety-link-qemu")]
    {
        // The emulator's default (`NXSAFE_EMU_KEY` unset).  QEMU bench only.
        Some([0u8; 32])
    }
    #[cfg(not(feature = "safety-link-qemu"))]
    {
        None
    }
}

mod transport {
    #[cfg(feature = "safety-link-qemu")]
    pub const NAME: Option<&str> = Some("qemu-virt-uart1");
    #[cfg(not(feature = "safety-link-qemu"))]
    pub const NAME: Option<&str> = None;

    pub fn init() {
        #[cfg(feature = "safety-link-qemu")]
        crate::drivers::safety_uart::init();
    }

    pub fn read(_buf: &mut [u8]) -> usize {
        #[cfg(feature = "safety-link-qemu")]
        {
            crate::drivers::safety_uart::read(_buf)
        }
        #[cfg(not(feature = "safety-link-qemu"))]
        {
            0
        }
    }

    pub fn write(_bytes: &[u8]) {
        #[cfg(feature = "safety-link-qemu")]
        {
            let _ = crate::drivers::safety_uart::write(_bytes);
        }
    }
}

/// `CARGO_PKG_VERSION` as `major << 16 | minor << 8 | patch`, the word the
/// MCU logs for the host.
fn fw_version_word() -> u32 {
    let mut word = 0u32;
    for part in env!("CARGO_PKG_VERSION").split('.').take(3) {
        let digits: String = part.chars().take_while(char::is_ascii_digit).collect();
        word = (word << 8) | (digits.parse::<u32>().unwrap_or(0) & 0xff);
    }
    word
}

struct Svc {
    link: HostLink<KernelPlatform>,
    deframer: Deframer,
    events: Vec<HostEvent>,
    /// A numerics block is waiting for the vitals catalog / lock.
    publish_pending: bool,
    /// Blocks published to the bus, and blocks dropped because a newer one
    /// arrived before the bus could take them.
    published: u32,
    unpublished: u32,
    last_lost_audit_ms: Option<u64>,
    tx_frames: u32,
    rx_frames: u32,
}

static SVC: Mutex<Option<Svc>> = Mutex::new(None);
static TICKING: AtomicBool = AtomicBool::new(false);
/// A session has been established this boot: device signals are the MCU's.
static EVER_UP: AtomicBool = AtomicBool::new(false);
/// The link is established right now (lock-free mirror for `vitals`).
static ESTABLISHED: AtomicBool = AtomicBool::new(false);
static TICKS_SKIPPED: AtomicU32 = AtomicU32::new(0);

impl Svc {
    fn new() -> Svc {
        transport::init();
        Svc {
            link: HostLink::new(
                KernelPlatform,
                if transport::NAME.is_some() {
                    device_key()
                } else {
                    None
                },
                Identity {
                    fw_version: fw_version_word(),
                    fw_hash: [0; 32],
                    catalog_digest: CATALOG_DIGEST,
                },
            ),
            deframer: Deframer::new(),
            events: Vec::new(),
            publish_pending: false,
            published: 0,
            unpublished: 0,
            last_lost_audit_ms: None,
            tx_frames: 0,
            rx_frames: 0,
        }
    }

    fn step(&mut self, now_ms: u64) {
        let mut sent = 0u32;
        let mut tx = |frame: &[u8]| {
            let mut bytes = [0u8; super::safety_stream::MAX_STREAM];
            if let Some(n) = super::safety_stream::encode(frame, &mut bytes) {
                transport::write(bytes.get(..n).unwrap_or(&[]));
                sent += 1;
            }
        };
        let mut chunk = [0u8; 256];
        let mut frame = [0u8; MAX_FRAME];
        let mut taken = 0usize;
        while taken < RX_BUDGET {
            let n = transport::read(&mut chunk);
            if n == 0 {
                break;
            }
            taken += n;
            let mut rest = chunk.get(..n).unwrap_or(&[]);
            loop {
                let took = self.deframer.push(rest);
                rest = rest.get(took..).unwrap_or(&[]);
                while let Some(len) = self.deframer.pop(&mut frame) {
                    self.rx_frames = self.rx_frames.wrapping_add(1);
                    self.link.on_frame(
                        frame.get(..len).unwrap_or(&[]),
                        now_ms,
                        &mut tx,
                        &mut self.events,
                    );
                }
                if rest.is_empty() {
                    break;
                }
            }
        }
        self.link.tick(now_ms, &mut tx, &mut self.events);
        self.tx_frames = self.tx_frames.wrapping_add(sent);

        let events = core::mem::take(&mut self.events);
        for event in &events {
            self.on_event(*event, now_ms);
        }
        ESTABLISHED.store(
            self.link.state() == LinkState::Established,
            Ordering::Release,
        );
        if self.publish_pending && publish(self.link.view()) {
            self.publish_pending = false;
            self.published = self.published.wrapping_add(1);
        }
    }

    fn on_event(&mut self, event: HostEvent, now_ms: u64) {
        match event {
            HostEvent::Up {
                fw_version,
                catalog_match,
            } => {
                EVER_UP.store(true, Ordering::Release);
                audit(
                    "safety_link/up",
                    if catalog_match {
                        AuditResult::Success
                    } else {
                        AuditResult::Failure
                    },
                    fw_version,
                );
            }
            HostEvent::Down => audit("safety_link/down", AuditResult::Failure, 0),
            HostEvent::Alarms {
                seq, top_priority, ..
            } => audit(
                "safety_link/alarm",
                AuditResult::Success,
                (seq & 0x00ff_ffff) | (u32::from(top_priority) << 24),
            ),
            HostEvent::Numerics => {
                if self.publish_pending {
                    self.unpublished = self.unpublished.wrapping_add(1);
                }
                self.publish_pending = true;
            }
            HostEvent::Lost { frames } => {
                let due = self
                    .last_lost_audit_ms
                    .is_none_or(|t| now_ms.saturating_sub(t) >= LOST_AUDIT_MS);
                if due {
                    self.last_lost_audit_ms = Some(now_ms);
                    audit("safety_link/lost", AuditResult::Failure, frames);
                }
            }
        }
    }
}

/// Chain row for one link event.  `user_id` 0: the link is the system, not
/// an operator.
fn audit(resource: &'static str, result: AuditResult, data: u32) {
    audit_log(0, AuditAction::SafetyLink, resource, result, data);
}

fn quality_of(wire: u8) -> Quality {
    match wire {
        QUALITY_OK => Quality::Ok,
        QUALITY_STALE => Quality::Stale,
        QUALITY_LEAD_OFF => Quality::LeadOff,
        // Disconnected and invalid: no usable value either way.
        _ => Quality::Disconnected,
    }
}

/// The view's numerics onto the local bed's bus.  `false` when the bus is
/// not there yet or busy; the caller retries on a later tick.
fn publish(view: &DeviceView) -> bool {
    let now = super::vitals::now_ms();
    super::vitals::device_publish(now, |bus, _cat| {
        for (idx, def) in TABLE.signals.iter().enumerate() {
            let Ok(signal_idx) = u16::try_from(idx) else {
                break;
            };
            // A signal the live catalog does not have is skipped: the screen
            // then has no widget for it either.
            let Some(slot) = bus.index(def.id) else {
                continue;
            };
            match def.kind {
                Kind::Wave => {}
                Kind::Numeric => {
                    if let Some((_, n)) = view.numeric(signal_idx, PART_NONE) {
                        bus.publish_numeric(
                            slot,
                            n.value_x10,
                            quality_of(n.quality),
                            Origin::Device,
                            now,
                        );
                    }
                }
                Kind::Group => {
                    let mut vals = [0i32; 8];
                    // The first non-OK part decides, as `safety_host::tile`.
                    let mut worst = QUALITY_OK;
                    let mut have = 0usize;
                    for (p, val) in vals.iter_mut().enumerate().take(def.parts.len()) {
                        let Ok(part) = u8::try_from(p) else {
                            break;
                        };
                        if let Some((_, n)) = view.numeric(signal_idx, part) {
                            *val = n.value_x10;
                            if worst == QUALITY_OK {
                                worst = n.quality;
                            }
                            have += 1;
                        }
                    }
                    // `publish_group` ignores a wrong part count whole.
                    if have == def.parts.len() {
                        bus.publish_group(
                            slot,
                            vals.get(..have).unwrap_or(&[]),
                            quality_of(worst),
                            Origin::Device,
                            now,
                        );
                    }
                }
            }
        }
    })
}

/// Drive the link: transport in, handshake / heartbeat out, bus and audit.
/// Cheap when there is nothing to do; safe to call from any pump origin.
pub fn tick() {
    if TICKING
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    match SVC.try_lock() {
        Some(mut guard) => {
            let now_ms = super::wallclock::monotonic_ms();
            guard.get_or_insert_with(Svc::new).step(now_ms);
        }
        None => {
            TICKS_SKIPPED.fetch_add(1, Ordering::Relaxed);
        }
    }
    TICKING.store(false, Ordering::Release);
}

/// A session has been established this boot.  From then on the monitoring
/// screen draws device signals from the MCU's frames only.
pub fn ever_up() -> bool {
    EVER_UP.load(Ordering::Acquire)
}

/// The MCU is the local bed's source right now (`vitals sim start` on the
/// local bed is refused while this holds).
pub fn device_active() -> bool {
    ESTABLISHED.load(Ordering::Acquire)
}

/// A copy of what the MCU last said, for the renderer; `None` before the
/// first session.  Called from the NXUI engine on core 0, never nested
/// inside `tick`, so the plain lock cannot contend.
pub fn view_snapshot() -> Option<DeviceView> {
    if !ever_up() {
        return None;
    }
    SVC.lock().as_ref().map(|s| s.link.view().clone())
}

/// What window `owner` handed the renderer for the snapshot it rendered.
/// One window owns the report at a time (`HostLink::set_report`).
pub fn set_report(owner: u32, report: RenderReport) {
    if let Some(s) = SVC.lock().as_mut() {
        s.link
            .set_report(owner, report, super::wallclock::monotonic_ms());
    }
}

/// A fresh id for a window that will report (never 0, never reused).
pub fn new_report_owner() -> u32 {
    static NEXT: AtomicU32 = AtomicU32::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

fn prio_name(p: u8) -> &'static str {
    match p {
        3 => "high",
        2 => "medium",
        1 => "low",
        _ => "?",
    }
}

/// `safety status`.
pub fn status_lines(out: &mut Vec<String>) {
    let guard = SVC.lock();
    let Some(s) = guard.as_ref() else {
        out.push(String::from("safety: link service not started"));
        return;
    };
    let Some(name) = transport::NAME else {
        out.push(String::from(
            "safety: link: no transport on this build (down)",
        ));
        return;
    };
    if !s.link.has_key() {
        out.push(String::from(
            "safety: link: no device key provisioned (down)",
        ));
        return;
    }
    let v = s.link.view();
    let state = match (s.link.state(), v.live) {
        (LinkState::Established, true) => "up",
        (LinkState::Established, false) => "silent",
        (LinkState::Handshaking, _) => "handshaking",
        (LinkState::Idle, _) => "down",
    };
    out.push(alloc::format!("safety: link: {state} transport={name}"));
    if let Some(peer) = v.peer {
        out.push(alloc::format!(
            "safety: mcu: fw={:#010x} catalog={}",
            peer.fw_version,
            if peer.catalog_match {
                "match"
            } else {
                "MISMATCH"
            }
        ));
    }
    let st = s.link.stats();
    out.push(alloc::format!(
        "safety: frames: rx={} tx={} resync={} crc={} tag={} replay={} session={} malformed={} lost={} handshakes={}",
        s.rx_frames,
        s.tx_frames,
        s.deframer.resyncs(),
        st.crc_fail,
        st.tag_fail,
        st.replay,
        st.wrong_session,
        st.malformed,
        st.lost_frames,
        st.handshakes
    ));
    out.push(alloc::format!(
        "safety: numerics: block={} entries={} published={} dropped={}",
        v.block_seq,
        v.numerics.len(),
        s.published,
        s.unpublished
    ));
    let r = s.link.heartbeat_report(super::wallclock::monotonic_ms());
    out.push(alloc::format!(
        "safety: screen: frame={} alarms_shown={} shown_mask={:#06x} alarm_seq={} block={}",
        r.frame_counter,
        r.alarms_shown,
        r.shown_mask,
        r.alarm_seq,
        r.block_seq
    ));
    if !v.alarms_current() {
        out.push(String::from("safety: alarms: not current"));
        return;
    }
    out.push(alloc::format!(
        "safety: alarms: seq={} active={} audio_pause={}s",
        v.alarm_seq,
        v.total_active,
        v.pause_remaining_s
    ));
    for a in &v.alarms {
        out.push(alloc::format!(
            "safety: alarm: {} id={:#06x} {}",
            prio_name(a.priority),
            a.alarm_id,
            a.text
        ));
    }
}
