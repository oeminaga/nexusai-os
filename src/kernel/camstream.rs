// Camera stream TCP service — receives MJPEG or raw RGB frames over TCP
// and displays them on the virtio-gpu framebuffer.
//
// Protocol v2 (MJPEG — preferred, lower bandwidth):
//   1. Client connects to port 9000
//   2. Client sends 8-byte header:
//        [0xCA, 0xFE, 0x00, 0x02]  — magic v2
//        [width_lo, width_hi]       — frame width  (LE u16)
//        [height_lo, height_hi]     — frame height (LE u16)
//   3. Per frame: 4-byte LE u32 JPEG length, then that many JPEG bytes
//   4. Server JPEG-decodes each frame and blits to display
//
// Protocol v1 (raw RGB — legacy):
//   Same header but magic [0xCA, 0xFE, 0x00, 0x01] and continuous raw
//   RGB888 frames (w*h*3 bytes each, no length prefix).
//
// The service runs on the cooperative scheduler alongside sshd/https.

extern crate alloc;
use alloc::vec::Vec;
use core::cell::UnsafeCell;

use crate::arch::aarch64;
use crate::drivers::camera;
use crate::drivers::hantro_jpeg;
use crate::drivers::vga;
use crate::kernel::audit::{AuditAction, AuditEntry, AuditResult, AUDIT_LOG};
use crate::kernel::crypto;
use crate::kernel::jpeg;
use crate::kernel::net;

const CAMSTREAM_PORT: u16 = 9000;
const CAMSTREAM_UDP_PORT: u16 = 9001;
const CAMSTREAM_WS_PORT: u16 = 9002;
const HEADER_SIZE: usize = 8;
const MAGIC_V1: [u8; 4] = [0xCA, 0xFE, 0x00, 0x01];
const MAGIC_V2: [u8; 4] = [0xCA, 0xFE, 0x00, 0x02];
const MAGIC_V3: [u8; 4] = [0xCA, 0xFE, 0x00, 0x03];

/// UDP datagram header: magic(4) + seq(2) + width(2) + height(2) + reserved(2)
const UDP_FRAME_HDR: usize = 14;

/// Maximum supported frame size (3840×2160 RGB888 = 24,883,200 bytes).
const MAX_FRAME_BYTES: usize = 3840 * 2160 * 3;
/// Maximum JPEG compressed frame (generous upper bound for 4K at high quality).
const MAX_JPEG_BYTES: usize = 2 * 1024 * 1024;
/// Cap on WebSocket RX accumulation buffer to prevent OOM under host flood.
/// Must be at least `MAX_JPEG_BYTES` + WS framing overhead so a single 4K
/// JPEG can fit.  Set to 3MB to allow one full frame plus partial next.
const MAX_WS_RX_BUF: usize = 3 * 1024 * 1024;

// ── Deferred event flags (zero-cost bitfield, no allocations) ─────────────
// Set in the streaming hot path; drained by the scheduler to feed
// logging::log_network() without blocking TCP.
const EVT_WS_CONNECT: u32 = 1 << 0;
const EVT_WS_DISCONNECT: u32 = 1 << 1;
const EVT_WS_HANDSHAKE: u32 = 1 << 2;
const EVT_WS_FIRST_FRAME: u32 = 1 << 3;
const EVT_UDP_RESOLUTION: u32 = 1 << 4;
const EVT_DECODE_FAIL: u32 = 1 << 5;
const EVT_CAM_STATS: u32 = 1 << 6;

// ── PHI-safe audit operation tags ─────────────────────────────────────────
// Use these as the `op_byte` for `phi_safe_audit_hash`.  The hash MUST NOT
// include any pixel data — only stream metadata (session/seq, w, h, op).
const OP_SESSION_OPEN: u8 = 0x10;
const OP_SESSION_CLOSE: u8 = 0x11;
const OP_FIRST_FRAME: u8 = 0x12;
const OP_FORMAT_CONVERT: u8 = 0x13;

/// PHI-safe audit hash: CRC32 over (`session_id_le` || `w_le` || `h_le` || `op_byte`).
/// Mirrors `medimg::phi_safe_audit_hash` — contains zero pixel data.
#[inline]
fn phi_safe_audit_hash(session_id: u32, width: u32, height: u32, op_byte: u8) -> u32 {
    let mut buf = [0u8; 13];
    buf[0..4].copy_from_slice(&session_id.to_le_bytes());
    buf[4..8].copy_from_slice(&width.to_le_bytes());
    buf[8..12].copy_from_slice(&height.to_le_bytes());
    buf[12] = op_byte;
    crypto::crc32(&buf)
}

/// Maximum number of UDP fragments per JPEG frame.  Cap at the smaller of
/// the wire-allowed `u16` range and the buffer cap so an attacker cannot
/// drive a 65535×1386 ≈ 91 MB allocation.
const MAX_FRAG_COUNT: u16 = ((MAX_FRAG_JPEG / FRAG_PAYLOAD_MAX) + 1) as u16;

#[inline]
fn audit_camstream(action: AuditAction, resource: &'static str, result: AuditResult, hash: u32) {
    AUDIT_LOG.log(AuditEntry {
        timestamp: 0,
        user_id: u32::MAX,
        action,
        resource,
        result,
        data_hash: hash,
        prev_entry_hash: [0u8; 32],
    });
}

/// Try to grow a `Vec<u8>` to exactly `n` bytes (zero-initialised) without
/// panicking on OOM.  All wire-driven allocations in this module funnel
/// through this helper so an attacker-supplied length cannot crash the
/// kernel via the panicking `vec!` macro.
#[inline]
fn try_alloc_u8(n: usize) -> Option<Vec<u8>> {
    let mut v: Vec<u8> = Vec::new();
    if v.try_reserve_exact(n).is_err() {
        return None;
    }
    v.resize(n, 0);
    Some(v)
}

/// `try_alloc_u8` for u32 slots (ARGB buffers).
#[inline]
fn try_alloc_u32(n: usize) -> Option<Vec<u32>> {
    let mut v: Vec<u32> = Vec::new();
    if v.try_reserve_exact(n).is_err() {
        return None;
    }
    v.resize(n, 0);
    Some(v)
}

#[derive(Clone, Copy, PartialEq)]
enum StreamMode {
    RawRgb,
    Mjpeg,
}

struct CamStreamState {
    server: net::TcpServer,
    running: bool,
    // Active connection tracking (one at a time)
    conn_active: bool,
    conn_idx: usize,
    // Header parsing
    header_buf: [u8; HEADER_SIZE],
    header_pos: usize,
    header_done: bool,
    mode: StreamMode,
    width: usize,
    height: usize,
    frame_size: usize, // raw RGB size (w*h*3)
    // Frame accumulation
    frame_buf: Vec<u8>,
    frame_pos: usize,
    // MJPEG: per-frame length prefix
    jpeg_len_buf: [u8; 4],
    jpeg_len_pos: usize,
    jpeg_frame_len: usize, // expected JPEG bytes for current frame
    pending_jpeg_buf: Vec<u8>,
    pending_jpeg_len: usize,
    // ARGB decode buffer (reused across frames — avoids RGB→ARGB per-pixel)
    argb_buf: Vec<u32>,
    frames_injected: u32,
    // Rate-limited display flush (decouple frame decode from GPU DMA)
    last_flush_tick: u64,
    flush_interval: u64, // counter ticks between display refreshes (~30Hz)
    batch_started: bool,
    // UDP fast-path state
    udp_rgb_buf: Vec<u8>,
    udp_argb_buf: Vec<u32>,
    udp_width: usize,
    udp_height: usize,
    udp_frame_size: usize,
    udp_frames: u32,
    udp_last_seq: u16,

    // Rate-limited display flush for UDP/WS path (~60 Hz)
    udp_last_flush_tick: u64,
    udp_flush_interval: u64,
    // Counter value of the most recent successfully decoded UDP frame.
    // Used to detect stream gone idle and restore the splash screen.
    udp_last_frame_tick: u64,
    // Deferred decode: handle_udp_datagram stores latest JPEG here;
    // poll_udp() decodes only the newest frame.
    udp_pending_jpeg: Vec<u8>,
    udp_pending_len: usize,
    udp_pending_seq: u16,
    udp_pending_w: usize,
    udp_pending_h: usize,
    udp_has_pending: bool,
    // Fragment reassembly for multi-datagram JPEG frames.
    // Each fragment carries a portion of the JPEG; reassemble before decode.
    udp_frag_buf: Vec<u8>,      // accumulates JPEG fragments
    udp_frag_pos: usize,        // bytes received so far
    udp_frag_seq: u16,          // seq of frame being assembled
    udp_frag_total: u16,        // expected number of fragments
    udp_frag_received: u16,     // fragments received for this seq
    udp_frag_bitmap: [u64; 16], // bitmap of received fragment indices (up to 1024)
    // WebSocket server state (port 9002) — TCP+WS transport (no fragmentation)
    // Heap-allocated separately to avoid stack overflow during Box::new()
    // (each TcpServer is ~672KB due to inline rx/tx buffers).
    ws_server: *mut net::TcpServer,
    ws_active: bool,
    ws_idx: usize,
    ws_handshake_done: bool,
    ws_rx_buf: Vec<u8>,
    ws_rx_len: usize,
    ws_frames: u32,
    // Deferred event flags — set in hot path, drained by scheduler
    pending_events: u32,
    // Deferred cam stats — set in hot path, drained by scheduler
    last_frame_num: u32,
    last_decode_us: u32,
    last_blit_us: u32,
    last_jpeg_sz: u32,
}

/// Pointer to the heap-allocated `CamStreamState`, populated by `init()`.
///
/// Wrapped in an `UnsafeCell` behind a `Sync` newtype to keep access through
/// a single well-defined surface (`state_mut()`).  Mirrors `SshdStatePtr` in
/// `sshd.rs`.
///
/// Single-threaded poll-loop invariant: this kernel is cooperative and
/// single-threaded; the camstream module runs in the cooperative scheduler,
/// the network IRQ handler (for UDP datagrams) only enqueues on the same
/// poll thread, and there is no preemption.  Callers MUST NOT retain the
/// returned `&'static mut` reference across yield points.  The pointer is
/// installed exactly once by `init()` and never freed for the OS lifetime.
struct CamStreamStatePtr(UnsafeCell<*mut CamStreamState>);
// Safety: see the poll-loop invariant documented directly above; the pointer is installed once by init() and never freed.
unsafe impl Sync for CamStreamStatePtr {}
impl CamStreamStatePtr {
    const fn new() -> Self {
        Self(UnsafeCell::new(core::ptr::null_mut()))
    }
}

static STATE_PTR: CamStreamStatePtr = CamStreamStatePtr::new();

/// Return a mutable reference to the camstream state, or `None` if `init()`
/// hasn't run yet.
///
/// # Safety
/// Cooperative single-threaded kernel; callers must not retain the returned
/// reference across yield points where another caller could also observe it.
#[allow(static_mut_refs)]
unsafe fn state_mut() -> Option<&'static mut CamStreamState> {
    // Safety: state_mut()'s contract (cooperative single-threaded kernel, no retention across yields; pointer installed once by init).
    let p = unsafe { *STATE_PTR.0.get() };
    if p.is_null() {
        None
    } else {
        // Safety: state_mut()'s contract (cooperative single-threaded kernel, no retention across yields; pointer installed once by init).
        Some(unsafe { &mut *p })
    }
}

/// Install the heap pointer.  Must be called exactly once at init time.
unsafe fn state_store(ptr: *mut CamStreamState) {
    // Safety: init-time single-threaded install of the heap state pointer.
    unsafe {
        *STATE_PTR.0.get() = ptr;
    }
}

pub fn init() -> bool {
    if !net::is_up() {
        return false;
    }

    // ── HIPAA gate: refuse to open unauthenticated PHI-ingress listeners ──
    // The camstream service exposes ports 9000 (TCP), 9001 (UDP) and 9002
    // (WebSocket) with NO authentication and NO transport encryption.  In
    // HIPAA strict mode this is unacceptable: every datagram or frame is
    // potential PHI (live patient video).  The listener must be wrapped in
    // a signed/authenticated channel (mTLS or kernel-managed session) before
    // it can be re-enabled in compliant deployments.
    let cfg = crate::kernel::security_config::CONFIG_MANAGER.config();
    if cfg.hipaa_mode {
        audit_camstream(
            AuditAction::CapabilityDeny,
            "camstream_disabled_hipaa",
            AuditResult::Denied,
            0,
        );
        return false;
    }

    // Non-HIPAA / development mode: opening listeners is allowed but every
    // session lifecycle event audit-logs (see `mark_session_open`,
    // `mark_session_close`, `mark_first_frame`).
    audit_camstream(
        AuditAction::ConfigChange,
        "camstream_init_dev_mode",
        AuditResult::Success,
        0,
    );

    // Safety: single-threaded init; the freshly boxed state is exclusively
    // ours until state_store publishes it below.
    unsafe {
        // Write the large stream state directly into heap-backed storage so
        // we never materialize the inline TcpServer on the primary boot stack.
        let mut boxed = alloc::boxed::Box::<CamStreamState>::new_uninit();
        let state_ptr = boxed.as_mut_ptr();
        core::ptr::addr_of_mut!((*state_ptr).server).write(net::TcpServer::new(CAMSTREAM_PORT));
        core::ptr::addr_of_mut!((*state_ptr).running).write(true);
        core::ptr::addr_of_mut!((*state_ptr).conn_active).write(false);
        core::ptr::addr_of_mut!((*state_ptr).conn_idx).write(0);
        core::ptr::addr_of_mut!((*state_ptr).header_buf).write([0u8; HEADER_SIZE]);
        core::ptr::addr_of_mut!((*state_ptr).header_pos).write(0);
        core::ptr::addr_of_mut!((*state_ptr).header_done).write(false);
        core::ptr::addr_of_mut!((*state_ptr).mode).write(StreamMode::RawRgb);
        core::ptr::addr_of_mut!((*state_ptr).width).write(0);
        core::ptr::addr_of_mut!((*state_ptr).height).write(0);
        core::ptr::addr_of_mut!((*state_ptr).frame_size).write(0);
        core::ptr::addr_of_mut!((*state_ptr).frame_buf).write(Vec::new());
        core::ptr::addr_of_mut!((*state_ptr).frame_pos).write(0);
        core::ptr::addr_of_mut!((*state_ptr).jpeg_len_buf).write([0u8; 4]);
        core::ptr::addr_of_mut!((*state_ptr).jpeg_len_pos).write(0);
        core::ptr::addr_of_mut!((*state_ptr).jpeg_frame_len).write(0);
        core::ptr::addr_of_mut!((*state_ptr).pending_jpeg_buf).write(Vec::new());
        core::ptr::addr_of_mut!((*state_ptr).pending_jpeg_len).write(0);
        core::ptr::addr_of_mut!((*state_ptr).argb_buf).write(Vec::new());
        core::ptr::addr_of_mut!((*state_ptr).frames_injected).write(0);
        core::ptr::addr_of_mut!((*state_ptr).last_flush_tick).write(0);
        core::ptr::addr_of_mut!((*state_ptr).flush_interval).write(0);
        core::ptr::addr_of_mut!((*state_ptr).batch_started).write(false);
        core::ptr::addr_of_mut!((*state_ptr).udp_rgb_buf).write(Vec::new());
        core::ptr::addr_of_mut!((*state_ptr).udp_argb_buf).write(Vec::new());
        core::ptr::addr_of_mut!((*state_ptr).udp_width).write(0);
        core::ptr::addr_of_mut!((*state_ptr).udp_height).write(0);
        core::ptr::addr_of_mut!((*state_ptr).udp_frame_size).write(0);
        core::ptr::addr_of_mut!((*state_ptr).udp_frames).write(0);
        core::ptr::addr_of_mut!((*state_ptr).udp_last_seq).write(0);
        core::ptr::addr_of_mut!((*state_ptr).udp_last_flush_tick).write(0);
        core::ptr::addr_of_mut!((*state_ptr).udp_flush_interval).write(0);
        core::ptr::addr_of_mut!((*state_ptr).udp_last_frame_tick).write(0);
        core::ptr::addr_of_mut!((*state_ptr).udp_pending_jpeg).write(Vec::new());
        core::ptr::addr_of_mut!((*state_ptr).udp_pending_len).write(0);
        core::ptr::addr_of_mut!((*state_ptr).udp_pending_seq).write(0);
        core::ptr::addr_of_mut!((*state_ptr).udp_pending_w).write(0);
        core::ptr::addr_of_mut!((*state_ptr).udp_pending_h).write(0);
        core::ptr::addr_of_mut!((*state_ptr).udp_has_pending).write(false);
        core::ptr::addr_of_mut!((*state_ptr).udp_frag_buf).write(Vec::new());
        core::ptr::addr_of_mut!((*state_ptr).udp_frag_pos).write(0);
        core::ptr::addr_of_mut!((*state_ptr).udp_frag_seq).write(0);
        core::ptr::addr_of_mut!((*state_ptr).udp_frag_total).write(0);
        core::ptr::addr_of_mut!((*state_ptr).udp_frag_received).write(0);
        core::ptr::addr_of_mut!((*state_ptr).udp_frag_bitmap).write([0u64; 16]);
        core::ptr::addr_of_mut!((*state_ptr).ws_server).write(core::ptr::null_mut());
        core::ptr::addr_of_mut!((*state_ptr).ws_active).write(false);
        core::ptr::addr_of_mut!((*state_ptr).ws_idx).write(0);
        core::ptr::addr_of_mut!((*state_ptr).ws_handshake_done).write(false);
        core::ptr::addr_of_mut!((*state_ptr).ws_rx_buf).write(Vec::new());
        core::ptr::addr_of_mut!((*state_ptr).ws_rx_len).write(0);
        core::ptr::addr_of_mut!((*state_ptr).ws_frames).write(0);
        core::ptr::addr_of_mut!((*state_ptr).pending_events).write(0);
        core::ptr::addr_of_mut!((*state_ptr).last_frame_num).write(0);
        core::ptr::addr_of_mut!((*state_ptr).last_decode_us).write(0);
        core::ptr::addr_of_mut!((*state_ptr).last_blit_us).write(0);
        core::ptr::addr_of_mut!((*state_ptr).last_jpeg_sz).write(0);

        let raw = alloc::boxed::Box::into_raw(boxed.assume_init());
        state_store(raw);

        // Allocate the WS TcpServer separately, also writing directly into
        // heap-backed storage so its inline TCP buffers never hit the stack.
        let mut ws_boxed = alloc::boxed::Box::<net::TcpServer>::new_uninit();
        ws_boxed
            .as_mut_ptr()
            .write(net::TcpServer::new(CAMSTREAM_WS_PORT));
        (*raw).ws_server = alloc::boxed::Box::into_raw(ws_boxed.assume_init());
        net::register_server(&raw mut (*raw).server);
        net::register_server((*raw).ws_server);
        net::register_udp_listener(CAMSTREAM_UDP_PORT, handle_udp_datagram);
    }
    true
}

/// Atomically take and return any pending event flags.
/// Called from the scheduler OUTSIDE the streaming hot path to feed
/// `logging::log_network()` without blocking TCP.
pub fn drain_events() -> u32 {
    // Safety: state_mut()'s contract (cooperative single-threaded kernel, no retention across yields; pointer installed once by init).
    let Some(s) = (unsafe { state_mut() }) else {
        return 0;
    };
    let flags = s.pending_events;
    s.pending_events = 0;
    flags
}

/// Return the latest cam stats (`frame_num`, `decode_us`, `blit_us`, `jpeg_sz`).
/// Called from the scheduler after `drain_events()` sees `EVT_CAM_STATS`.
pub fn last_cam_stats() -> (u32, u32, u32, u32) {
    // Safety: state_mut()'s contract (cooperative single-threaded kernel, no retention across yields; pointer installed once by init).
    let Some(s) = (unsafe { state_mut() }) else {
        return (0, 0, 0, 0);
    };
    (
        s.last_frame_num,
        s.last_decode_us,
        s.last_blit_us,
        s.last_jpeg_sz,
    )
}

/// RX scratch for `poll` / `poll_ws` (64 KiB each, kept off the stack —
/// 2026-11-26 Plan D final wave: both were locals, probed on every pass).
static TCP_RX_SCRATCH: spin::Mutex<[u8; 65536]> = spin::Mutex::new([0; 65536]);
static WS_RX_SCRATCH: spin::Mutex<[u8; 65536]> = spin::Mutex::new([0; 65536]);

pub fn poll() {
    // Safety: state_mut()'s contract (cooperative single-threaded kernel, no retention across yields; pointer installed once by init).
    let Some(s) = (unsafe { state_mut() }) else {
        return;
    };
    if !s.running {
        return;
    }

    // Recycle dead TCP connections on both servers so slots stay available.
    for ci in 0..net::MAX_TCP_CONNS {
        let st = s.server.conns[ci].state;
        if st == net::TcpState::CloseWait || st == net::TcpState::Done {
            s.server.conns[ci].state = net::TcpState::Closed;
        }
    }

    // Process WebSocket connections (may deposit pending frame)
    poll_ws(s);

    // Process deferred UDP frame (decode + blit outside network handler).
    // After decode (which can take tens of ms), immediately re-drain the WS
    // for newer frames that arrived during decode.  This minimises staleness:
    // without the re-drain the guest would display a frame that is one full
    // scheduler cycle old.
    poll_udp(s);
    // Re-drain: if a newer frame arrived during decode, decode it immediately.
    // Bounded to 2 extra cycles to avoid starving other scheduler tasks.
    for _ in 0..2 {
        if !s.udp_has_pending {
            poll_ws(s);
        }
        if s.udp_has_pending {
            poll_udp(s);
        } else {
            break;
        }
    }

    // ── UDP stream idle-timeout: restore splash screen ─────────────────────
    // If the UDP/WS stream was active (we have decoded at least one frame) but
    // no frame has arrived for 3 seconds, treat the stream as gone and redraw
    // the boot logo so the display doesn't freeze on the last camera frame.
    if s.udp_flush_interval != 0 && s.udp_last_frame_tick != 0 && !s.udp_has_pending {
        let now = aarch64::counter_value();
        let freq = aarch64::counter_frequency_hz();
        let idle_ticks = now.wrapping_sub(s.udp_last_frame_tick);
        if idle_ticks >= freq * 3 {
            // Reset stream state so the next arriving stream starts fresh.
            s.udp_flush_interval = 0;
            s.udp_last_frame_tick = 0;
            s.udp_last_flush_tick = 0;
            s.udp_frames = 0;
            s.udp_has_pending = false;
            s.udp_frag_pos = 0;
            s.udp_frag_received = 0;
            s.udp_frag_total = 0;
            vga::set_defer_scanout_flush(false);
            // Redraw the boot logo / splash screen.
            crate::drivers::vga::play_boot_logo_animation();
        }
    }

    // Accept new connection (first available Established slot)
    if !s.conn_active {
        // Recycle dead connections (done in main cleanup above)
        for ci in 0..net::MAX_TCP_CONNS {
            if s.server.conns[ci].state == net::TcpState::Established {
                s.conn_active = true;
                s.conn_idx = ci;
                s.header_pos = 0;
                s.header_done = false;
                s.frame_pos = 0;
                s.jpeg_len_pos = 0;
                s.jpeg_frame_len = 0;
                s.pending_jpeg_len = 0;
                s.frames_injected = 0;
                // Defer automatic flush_scanout in draw_rgb_buffer_scaled
                // so we can rate-limit the expensive DMA transfer to ~60Hz.
                let freq = aarch64::counter_frequency_hz();
                s.flush_interval = freq / 60; // ~16ms between flushes
                s.last_flush_tick = aarch64::counter_value();
                s.batch_started = true;
                vga::set_defer_scanout_flush(true);
                break;
            }
        }
    }
    if !s.conn_active {
        return;
    }

    // Check connection still alive — only Established can receive data
    let ci = s.conn_idx;
    if s.server.conns[ci].state != net::TcpState::Established {
        // Connection closing or closed — drain any remaining rx, then reset
        if s.server.conns[ci].state == net::TcpState::CloseWait {
            s.server.conns[ci].state = net::TcpState::Closed;
        }
        present_pending_mjpeg(s, true);
        if s.batch_started {
            vga::set_defer_scanout_flush(false);
            s.batch_started = false;
        }
        // Audit: TCP camstream session closed (PHI-safe metadata only).
        audit_camstream(
            AuditAction::DataRead,
            "camstream_session_close",
            AuditResult::Success,
            phi_safe_audit_hash(
                s.frames_injected,
                s.width as u32,
                s.height as u32,
                OP_SESSION_CLOSE,
            ),
        );
        s.conn_active = false;
        return;
    }

    // Drain RX buffer fully in a loop to maximize throughput.
    // Use a large scratch buffer to consume as much data per poll as possible.
    // Static, not a local (2026-11-26, Plan D final wave stack audit): the
    // 64 KiB array made `poll`'s prologue probe 64 KiB of stack on every
    // main-loop pass and every pump.  try_lock: a nested `poll` (the
    // `camera stream` loop pumps from inside one) skips the drain.
    let Some(mut tmp) = TCP_RX_SCRATCH.try_lock() else {
        return;
    };
    let mut polls_since_data = 0u32;
    loop {
        let n = {
            let conn = &mut s.server.conns[ci];
            conn.rx_pop(&mut tmp[..])
        };
        if n == 0 {
            // No data in RX ring — poll for more segments.
            // If we already polled without getting data, stop.
            if polls_since_data >= 8 {
                break;
            }
            // Pump, don't drain (2026-09-29, SVC / core-kernel-v02): net::poll is the single RX owner; the pump also services the listeners (rate-limited) and is a no-op off core 0.
            crate::kernel::svc::service_pump(crate::kernel::svc::PumpOrigin::ClientWait);
            polls_since_data += 1;
            continue;
        }
        polls_since_data = 0;

        let mut consumed = 0usize;

        // Parse header if not done
        if !s.header_done {
            while consumed < n && s.header_pos < HEADER_SIZE {
                s.header_buf[s.header_pos] = tmp[consumed];
                s.header_pos += 1;
                consumed += 1;
            }
            if s.header_pos >= HEADER_SIZE {
                // Accept both v1 (raw) and v2 (MJPEG) magic
                if s.header_buf[0..4] == MAGIC_V2 {
                    s.mode = StreamMode::Mjpeg;
                } else if s.header_buf[0..4] == MAGIC_V1 {
                    s.mode = StreamMode::RawRgb;
                } else {
                    s.conn_active = false;
                    return;
                }
                s.width = u16::from_le_bytes([s.header_buf[4], s.header_buf[5]]) as usize;
                s.height = u16::from_le_bytes([s.header_buf[6], s.header_buf[7]]) as usize;
                // Cap dimensions BEFORE multiplying so we never overflow
                // `usize` on `width * height * 3`.
                if s.width == 0 || s.height == 0 || s.width > 3840 || s.height > 2160 {
                    s.conn_active = false;
                    return;
                }
                s.frame_size = s.width.saturating_mul(s.height).saturating_mul(3);
                if s.frame_size == 0 || s.frame_size > MAX_FRAME_BYTES {
                    s.conn_active = false;
                    return;
                }
                let pixel_count = s.width.saturating_mul(s.height);
                if s.mode == StreamMode::Mjpeg {
                    // Pre-allocate JPEG receive buffer and ARGB decode buffer
                    // via fallible try_reserve_exact paths so an attacker
                    // cannot panic the kernel by exhausting the heap.
                    let Some(frame_buf) = try_alloc_u8(MAX_JPEG_BYTES) else {
                        s.conn_active = false;
                        return;
                    };
                    let Some(pending_buf) = try_alloc_u8(MAX_JPEG_BYTES) else {
                        s.conn_active = false;
                        return;
                    };
                    let Some(argb) = try_alloc_u32(pixel_count) else {
                        s.conn_active = false;
                        return;
                    };
                    s.frame_buf = frame_buf;
                    s.pending_jpeg_buf = pending_buf;
                    s.argb_buf = argb;
                } else {
                    let Some(buf) = try_alloc_u8(s.frame_size) else {
                        s.conn_active = false;
                        return;
                    };
                    s.frame_buf = buf;
                }
                s.frame_pos = 0;
                s.header_done = true;

                // Audit: TCP camstream session opened (PHI-safe metadata only)
                let session_id = aarch64::counter_value() as u32;
                audit_camstream(
                    AuditAction::DataRead,
                    "camstream_session_open",
                    AuditResult::Success,
                    phi_safe_audit_hash(
                        session_id,
                        s.width as u32,
                        s.height as u32,
                        OP_SESSION_OPEN,
                    ),
                );
                if s.mode == StreamMode::Mjpeg && s.width != s.height {
                    audit_camstream(
                        AuditAction::DataRead,
                        "camstream_format_convert",
                        AuditResult::Success,
                        phi_safe_audit_hash(
                            session_id,
                            s.width as u32,
                            s.height as u32,
                            OP_FORMAT_CONVERT,
                        ),
                    );
                }

                // Only register with camera driver if within its buffer limits;
                // camstream blits directly via draw_rgb_buffer regardless.
                if s.width <= camera::CAM_MAX_WIDTH && s.height <= camera::CAM_MAX_HEIGHT {
                    camera::open_host_stream(s.width, s.height, 0);
                }
            }
        }

        // Accumulate frame data — process ALL bytes from this chunk
        while s.header_done && consumed < n {
            match s.mode {
                StreamMode::RawRgb => {
                    let remaining = s.frame_size - s.frame_pos;
                    let avail = n - consumed;
                    let copy_len = avail.min(remaining);
                    s.frame_buf[s.frame_pos..s.frame_pos + copy_len]
                        .copy_from_slice(&tmp[consumed..consumed + copy_len]);
                    s.frame_pos += copy_len;
                    consumed += copy_len;

                    if s.frame_pos >= s.frame_size {
                        let (dw, dh) = vga::display_resolution();
                        vga::draw_rgb_buffer_scaled(
                            s.width,
                            s.height,
                            dw,
                            dh,
                            &s.frame_buf[..s.frame_size],
                        );
                        if s.frames_injected == 0 {
                            audit_camstream(
                                AuditAction::DataRead,
                                "camstream_first_frame",
                                AuditResult::Success,
                                phi_safe_audit_hash(
                                    0,
                                    s.width as u32,
                                    s.height as u32,
                                    OP_FIRST_FRAME,
                                ),
                            );
                        }
                        s.frames_injected += 1;
                        s.frame_pos = 0;
                        // Rate-limited display refresh
                        maybe_flush_display(
                            s.batch_started,
                            &mut s.last_flush_tick,
                            s.flush_interval,
                        );
                    }
                }
                StreamMode::Mjpeg => {
                    // Read 4-byte length prefix if not yet complete
                    while s.jpeg_len_pos < 4 && consumed < n {
                        s.jpeg_len_buf[s.jpeg_len_pos] = tmp[consumed];
                        s.jpeg_len_pos += 1;
                        consumed += 1;
                    }
                    if s.jpeg_len_pos < 4 {
                        break; // need more data for length
                    }
                    if s.jpeg_frame_len == 0 {
                        s.jpeg_frame_len = u32::from_le_bytes(s.jpeg_len_buf) as usize;
                        if s.jpeg_frame_len == 0 || s.jpeg_frame_len > MAX_JPEG_BYTES {
                            s.conn_active = false;
                            return;
                        }
                        s.frame_pos = 0;
                    }

                    // Accumulate JPEG data
                    let remaining = s.jpeg_frame_len - s.frame_pos;
                    let avail = n - consumed;
                    let copy_len = avail.min(remaining);
                    s.frame_buf[s.frame_pos..s.frame_pos + copy_len]
                        .copy_from_slice(&tmp[consumed..consumed + copy_len]);
                    s.frame_pos += copy_len;
                    consumed += copy_len;

                    if s.frame_pos >= s.jpeg_frame_len {
                        // Keep only the newest complete JPEG. Defer decode until
                        // we've drained all available RX data so we skip stale
                        // frames and only decode the freshest one.
                        s.pending_jpeg_buf[..s.jpeg_frame_len]
                            .copy_from_slice(&s.frame_buf[..s.jpeg_frame_len]);
                        s.pending_jpeg_len = s.jpeg_frame_len;
                        // Reset for next frame
                        s.frame_pos = 0;
                        s.jpeg_len_pos = 0;
                        s.jpeg_frame_len = 0;

                        // Send a window-update ACK *before* decoding so the
                        // sender can push the next frame while we decode this
                        // one.  Without this the sender stalls on zero-window
                        // until decode + blit finish.
                        {
                            let conn = &mut s.server.conns[ci];
                            conn.request_window_update();
                        }
                        crate::kernel::svc::service_pump(
                            crate::kernel::svc::PumpOrigin::ClientWait,
                        );
                    }
                }
            }
        }

        // Also poll the network to drain any queued TCP segments and send ACKs
        // so the sender can push more data without waiting for the next
        // scheduler tick.
        crate::kernel::svc::service_pump(crate::kernel::svc::PumpOrigin::ClientWait);
    }

    present_pending_mjpeg(s, false);
}

/// Rate-limited display refresh: commit the framebuffer to the GPU at
/// most ~60 Hz so the expensive DMA transfer doesn't block every frame.
#[inline]
fn maybe_flush_display(batch_started: bool, last_flush_tick: &mut u64, flush_interval: u64) {
    if !batch_started {
        return;
    }
    let now = aarch64::counter_value();
    if now.wrapping_sub(*last_flush_tick) >= flush_interval {
        vga::flush_scanout_now();
        *last_flush_tick = now;
    }
}

#[inline]
fn present_pending_mjpeg(s: &mut CamStreamState, force: bool) {
    if s.mode != StreamMode::Mjpeg || s.pending_jpeg_len == 0 {
        return;
    }

    let now = aarch64::counter_value();
    if !force && s.batch_started && now.wrapping_sub(s.last_flush_tick) < s.flush_interval {
        return;
    }

    let w = s.width;
    let h = s.height;
    // Defensive cap: width/height already validated at header parse, but
    // recheck here so a stray oversized state can never drive a panicking
    // pixel_count multiplication.
    if w == 0 || h == 0 || w > 3840 || h > 2160 {
        s.pending_jpeg_len = 0;
        return;
    }
    let pixel_count = w.saturating_mul(h);
    let (disp_w, disp_h) = vga::display_resolution();
    let is_half_res = w > 0 && h > 0 && disp_w == w * 2 && disp_h == h * 2;

    let mut frame_committed = false;
    if is_half_res {
        // ── 2× upscale path (e.g. 1080p stream → 4K display) ──────────
        // Decode to heap buffer at native res, then NEON 2× blit to framebuffer.
        if s.argb_buf.len() < pixel_count {
            if let Some(v) = try_alloc_u32(pixel_count) {
                s.argb_buf = v;
            } else {
                s.pending_jpeg_len = 0;
                return;
            }
        }
        if let Ok((_dw, _dh)) = decode_jpeg_argb(
            &s.pending_jpeg_buf[..s.pending_jpeg_len],
            &mut s.argb_buf[..pixel_count],
            w,
        ) {
            // Use framebuffer_direct_ptr_at for stride-aware NEON upscale
            if let Some((fb_ptr, stride_px)) = vga::framebuffer_direct_ptr_at(0, 0, disp_w, disp_h)
            {
                // Safety: upscale_2x_neon's contract — fb_ptr/stride_px came from vga::framebuffer_direct_ptr_at (valid for stride_px*2h u32s); the source slice is pixel_count long.
                unsafe {
                    upscale_2x_neon(&s.argb_buf[..pixel_count], fb_ptr, w, h, stride_px);
                }
                vga::mark_frame_rendered(0, disp_h);
            } else {
                // Fallback: generic scaled blit
                vga::draw_argb_buffer_scaled(w, h, disp_w, disp_h, &s.argb_buf[..pixel_count]);
            }
            frame_committed = true;
            s.frames_injected += 1;
            maybe_flush_display(s.batch_started, &mut s.last_flush_tick, s.flush_interval);
        }
    } else if w == disp_w && h == disp_h {
        // ── Exact match: decode directly into the framebuffer (zero-copy) ─
        if let Some((fb_ptr, stride_px)) = vga::framebuffer_direct_ptr_at(0, 0, w, h) {
            let fb_len = stride_px * h;
            // Safety: fb_ptr/stride_px came from vga::framebuffer_direct_ptr_at — valid for stride_px*h u32s; we hold the FB exclusively in deferred-flush mode.
            let fb_slice = unsafe { core::slice::from_raw_parts_mut(fb_ptr, fb_len) };
            if decode_jpeg_argb(
                &s.pending_jpeg_buf[..s.pending_jpeg_len],
                fb_slice,
                stride_px,
            )
            .is_ok()
            {
                vga::mark_frame_rendered(0, h);
                frame_committed = true;
                s.frames_injected += 1;
                maybe_flush_display(s.batch_started, &mut s.last_flush_tick, s.flush_interval);
            }
        } else {
            // Software fallback
            if s.argb_buf.len() < pixel_count {
                if let Some(v) = try_alloc_u32(pixel_count) {
                    s.argb_buf = v;
                } else {
                    s.pending_jpeg_len = 0;
                    return;
                }
            }
            if decode_jpeg_argb(
                &s.pending_jpeg_buf[..s.pending_jpeg_len],
                &mut s.argb_buf[..pixel_count],
                w,
            )
            .is_ok()
            {
                vga::draw_argb_buffer_scaled(w, h, disp_w, disp_h, &s.argb_buf[..pixel_count]);
                frame_committed = true;
                s.frames_injected += 1;
                maybe_flush_display(s.batch_started, &mut s.last_flush_tick, s.flush_interval);
            }
        }
    } else {
        // ── General scaled path ────────────────────────────────────────
        if s.argb_buf.len() < pixel_count {
            if let Some(v) = try_alloc_u32(pixel_count) {
                s.argb_buf = v;
            } else {
                s.pending_jpeg_len = 0;
                return;
            }
        }
        if decode_jpeg_argb(
            &s.pending_jpeg_buf[..s.pending_jpeg_len],
            &mut s.argb_buf[..pixel_count],
            w,
        )
        .is_ok()
        {
            vga::draw_argb_buffer_scaled(w, h, disp_w, disp_h, &s.argb_buf[..pixel_count]);
            frame_committed = true;
            s.frames_injected += 1;
            maybe_flush_display(s.batch_started, &mut s.last_flush_tick, s.flush_interval);
        }
    }

    if frame_committed && s.frames_injected == 1 {
        audit_camstream(
            AuditAction::DataRead,
            "camstream_first_frame",
            AuditResult::Success,
            phi_safe_audit_hash(0, w as u32, h as u32, OP_FIRST_FRAME),
        );
    }

    s.pending_jpeg_len = 0;
}

/// Returns (`frames_injected`, width, height, connected)
pub fn status() -> (u32, usize, usize, bool) {
    // Safety: state_mut()'s contract (cooperative single-threaded kernel, no retention across yields; pointer installed once by init).
    let s = match unsafe { state_mut() } {
        Some(s) => &*s,
        None => return (0, 0, 0, false),
    };
    let total = s
        .frames_injected
        .wrapping_add(s.udp_frames)
        .wrapping_add(s.ws_frames);
    let w = if s.udp_width > 0 {
        s.udp_width
    } else {
        s.width
    };
    let h = if s.udp_height > 0 {
        s.udp_height
    } else {
        s.height
    };
    (
        total,
        w,
        h,
        s.conn_active || s.udp_frames > 0 || s.ws_active,
    )
}

// ── WebSocket fast-path ───────────────────────────────────────────────────
//
// Protocol v4 — WebSocket binary frames over TCP (port 9002):
//   Standard WebSocket handshake (HTTP 101 upgrade), then binary frames.
//   Each binary frame payload: width_le16(2) + height_le16(2) + jpeg_data.
//
//   Advantages over UDP v3:
//   - TCP handles segmentation — no app-level fragmentation or reassembly.
//   - Fewer virtio-net transactions (TCP batches data into large segments).
//   - WebSocket provides clean message boundaries.
//   - QEMU slirp handles TCP more efficiently than UDP.

fn poll_ws(s: &mut CamStreamState) {
    // ── Drain TCP RX into ws_rx_buf (capped to prevent OOM) ───────────────
    // Drain current TCP RX, then do bounded net::poll() rounds to gather
    // more segments.  This lets us accumulate a full frame (~36KB) within
    // a single scheduler cycle instead of needing 6-7 cycles.
    // Bounded to MAX_DRAIN_POLLS to avoid starving other tasks.
    const MAX_DRAIN_POLLS: usize = 32;

    // ── Frame processing — scan all buffered WS frames, keep only latest ──
    // When the host sends faster than we decode, multiple frames pile up.
    // Decoding stale frames is wasted CPU — skip to the newest one.
    use crate::kernel::ws;

    if s.ws_server.is_null() {
        return;
    }
    // Safety: ws_server was installed by init as a live heap WsServer; the
    // poll path is single-threaded (state_mut contract).
    let ws_srv = unsafe { &mut *s.ws_server };
    // ── Always recycle dead connections so slots are available ────────────
    for ci in 0..net::MAX_TCP_CONNS {
        let st = ws_srv.conns[ci].state;
        if st == net::TcpState::CloseWait || st == net::TcpState::Done {
            ws_srv.conns[ci].state = net::TcpState::Closed;
        }
    }

    if !s.ws_active {
        for ci in 0..net::MAX_TCP_CONNS {
            if ws_srv.conns[ci].state == net::TcpState::Established {
                s.ws_active = true;
                s.ws_idx = ci;
                s.ws_handshake_done = false;
                s.ws_rx_len = 0;
                s.ws_frames = 0;
                if s.ws_rx_buf.is_empty() {
                    if let Some(v) = try_alloc_u8(65536) {
                        s.ws_rx_buf = v;
                    } else {
                        // OOM: refuse the WS session rather than panicking.
                        ws_srv.conns[ci].state = net::TcpState::Closed;
                        s.ws_active = false;
                        return;
                    }
                }
                s.pending_events |= EVT_WS_CONNECT;
                // Audit: WS session opened (no PHI).
                audit_camstream(
                    AuditAction::DataRead,
                    "camstream_session_open",
                    AuditResult::Success,
                    phi_safe_audit_hash(aarch64::counter_value() as u32, 0, 0, OP_SESSION_OPEN),
                );
                break;
            }
        }
    }
    if !s.ws_active {
        return;
    }

    let ci = s.ws_idx;
    if ws_srv.conns[ci].state != net::TcpState::Established {
        s.pending_events |= EVT_WS_DISCONNECT;
        if ws_srv.conns[ci].state == net::TcpState::CloseWait {
            ws_srv.conns[ci].state = net::TcpState::Closed;
        }
        // Audit: WS session closed (PHI-safe metadata only).
        audit_camstream(
            AuditAction::DataRead,
            "camstream_session_close",
            AuditResult::Success,
            phi_safe_audit_hash(s.ws_frames, 0, 0, OP_SESSION_CLOSE),
        );
        s.ws_active = false;
        return;
    }

    // Static scratch, as in `poll` (2026-11-26 stack audit).
    let Some(mut tmp) = WS_RX_SCRATCH.try_lock() else {
        return;
    };
    let mut polls_done = 0usize;
    loop {
        // Inner loop: drain everything currently in the TCP RX ring
        loop {
            // Stop draining if buffer is already at cap — TCP backpressure
            if s.ws_rx_len >= MAX_WS_RX_BUF {
                break;
            }
            let n = ws_srv.conns[ci].rx_pop(&mut tmp[..]);
            if n == 0 {
                break;
            }

            // Grow buffer if needed, but never beyond cap
            let need = s.ws_rx_len + n;
            if need > s.ws_rx_buf.len() {
                let new_cap = need.max(s.ws_rx_buf.len() * 2).clamp(65536, MAX_WS_RX_BUF);
                if new_cap < need {
                    // Can't fit — stop draining, rely on TCP backpressure
                    break;
                }
                let Some(mut new_buf) = try_alloc_u8(new_cap) else {
                    break;
                };
                new_buf[..s.ws_rx_len].copy_from_slice(&s.ws_rx_buf[..s.ws_rx_len]);
                s.ws_rx_buf = new_buf;
            }
            s.ws_rx_buf[s.ws_rx_len..s.ws_rx_len + n].copy_from_slice(&tmp[..n]);
            s.ws_rx_len += n;
        }

        // If we have enough data for at least one frame, or hit poll limit, stop
        if s.ws_rx_len >= MAX_WS_RX_BUF || polls_done >= MAX_DRAIN_POLLS {
            break;
        }
        // Do one net::poll() to receive more TCP segments
        let before = s.ws_rx_len;
        crate::kernel::svc::service_pump(crate::kernel::svc::PumpOrigin::ClientWait);
        polls_done += 1;

        // Inner drain again after poll
        let mut got_data = false;
        loop {
            if s.ws_rx_len >= MAX_WS_RX_BUF {
                break;
            }
            let n = ws_srv.conns[ci].rx_pop(&mut tmp[..]);
            if n == 0 {
                break;
            }
            got_data = true;
            let need = s.ws_rx_len + n;
            if need > s.ws_rx_buf.len() {
                let new_cap = need.max(s.ws_rx_buf.len() * 2).clamp(65536, MAX_WS_RX_BUF);
                if new_cap < need {
                    break;
                }
                let Some(mut new_buf) = try_alloc_u8(new_cap) else {
                    break;
                };
                new_buf[..s.ws_rx_len].copy_from_slice(&s.ws_rx_buf[..s.ws_rx_len]);
                s.ws_rx_buf = new_buf;
            }
            s.ws_rx_buf[s.ws_rx_len..s.ws_rx_len + n].copy_from_slice(&tmp[..n]);
            s.ws_rx_len += n;
        }

        // If poll produced no new data two consecutive times, stop waiting
        if !got_data && s.ws_rx_len == before {
            break;
        }
    }

    if s.ws_rx_len == 0 {
        return;
    }

    // ── Handshake phase ──────────────────────────────────────────────────
    if !s.ws_handshake_done {
        use crate::kernel::ws;

        // Look for \r\n\r\n terminator
        let mut hdr_end = 0;
        for i in 0..s.ws_rx_len.saturating_sub(3) {
            if &s.ws_rx_buf[i..i + 4] == b"\r\n\r\n" {
                hdr_end = i + 4;
                break;
            }
        }
        if hdr_end == 0 {
            return; // need more data
        }

        if let Some(key) = ws::extract_ws_key(&s.ws_rx_buf[..hdr_end]) {
            let accept = ws::compute_accept_key(key);
            let resp = ws::build_upgrade_response(&accept);
            let resp_bytes = resp.as_bytes();

            // Send 101 response (may need multiple pushes for 4KB TX cap)
            let mut sent = 0;
            while sent < resp_bytes.len() {
                let n = ws_srv.conns[ci].tx_push(&resp_bytes[sent..]);
                sent += n;
                if n == 0 {
                    crate::kernel::svc::service_pump(crate::kernel::svc::PumpOrigin::ClientWait);
                }
            }
            crate::kernel::svc::service_pump(crate::kernel::svc::PumpOrigin::ClientWait);

            s.ws_handshake_done = true;

            // Shift out consumed handshake bytes
            if hdr_end < s.ws_rx_len {
                s.ws_rx_buf.copy_within(hdr_end..s.ws_rx_len, 0);
                s.ws_rx_len -= hdr_end;
            } else {
                s.ws_rx_len = 0;
            }

            // UART only — logging FS I/O stalls TCP
            s.pending_events |= EVT_WS_HANDSHAKE;
        } else {
            // Bad request — drop connection
            s.ws_active = false;
            ws_srv.conns[ci].state = net::TcpState::Closed;
            return;
        }
    }

    // First pass: find the *last* complete binary frame in the buffer.
    // Also handle control frames (ping/close) along the way.
    let mut last_binary_offset: Option<usize> = None; // byte offset of last binary frame start
    let mut last_binary_frame: Option<ws::WsFrame> = None;
    let mut scan_pos: usize = 0;
    let mut total_consumed: usize = 0;

    loop {
        if scan_pos + 2 > s.ws_rx_len {
            break;
        }
        // camstream is a WebSocket server; client→server frames MUST be
        // masked (RFC 6455 §5.1).  `parse_frame` enforces this when the
        // role is `Server` and rejects unmasked / reserved-opcode / oversize
        // frames as protocol errors.
        let Some(frame) = ws::parse_frame(&s.ws_rx_buf[scan_pos..s.ws_rx_len], ws::WsRole::Server)
        else {
            break;
        };

        match frame.opcode {
            ws::OP_BINARY => {
                last_binary_offset = Some(scan_pos);
                last_binary_frame = Some(frame);
                scan_pos += frame.total_len;
                total_consumed = scan_pos;
            }
            ws::OP_PING => {
                // Unmask if needed
                if frame.masked {
                    let abs_start = scan_pos + frame.payload_offset;
                    let abs_end = abs_start + frame.payload_len;
                    ws::unmask(&mut s.ws_rx_buf[abs_start..abs_end], frame.mask_key);
                }
                let hdr = ws::encode_header(ws::OP_PONG, frame.payload_len);
                ws_srv.conns[ci].tx_push(&hdr);
                if frame.payload_len > 0 {
                    let abs_start = scan_pos + frame.payload_offset;
                    let abs_end = abs_start + frame.payload_len;
                    ws_srv.conns[ci].tx_push(&s.ws_rx_buf[abs_start..abs_end]);
                }
                crate::kernel::svc::service_pump(crate::kernel::svc::PumpOrigin::ClientWait);
                scan_pos += frame.total_len;
                total_consumed = scan_pos;
            }
            ws::OP_CLOSE => {
                let hdr = ws::encode_header(ws::OP_CLOSE, 0);
                ws_srv.conns[ci].tx_push(&hdr);
                return;
            }
            _ => {
                scan_pos += frame.total_len;
                total_consumed = scan_pos;
            }
        }
    }

    // Process the LAST binary frame only (skip all older ones)
    if let (Some(offset), Some(frame)) = (last_binary_offset, last_binary_frame) {
        // Unmask payload in-place
        if frame.masked {
            let abs_start = offset + frame.payload_offset;
            let abs_end = abs_start + frame.payload_len;
            ws::unmask(&mut s.ws_rx_buf[abs_start..abs_end], frame.mask_key);
        }

        let poff = offset + frame.payload_offset;
        let plen = frame.payload_len;
        if plen > 4 {
            let w = u16::from_le_bytes([s.ws_rx_buf[poff], s.ws_rx_buf[poff + 1]]) as usize;
            let h = u16::from_le_bytes([s.ws_rx_buf[poff + 2], s.ws_rx_buf[poff + 3]]) as usize;
            let jpeg_off = poff + 4;
            let jpeg_len = plen.saturating_sub(4);

            // Cap the wire-supplied JPEG length BEFORE any allocation so an
            // attacker can't drive a panicking >2 MB allocation.  Also enforce
            // dimension caps and basic non-zero invariants.
            if w == 0
                || w > 3840
                || h == 0
                || h > 2160
                || jpeg_len == 0
                || jpeg_len > MAX_JPEG_BYTES
            {
                // Drop session — protocol violation / oversize frame.
                s.pending_events |= EVT_WS_DISCONNECT;
                ws_srv.conns[ci].state = net::TcpState::Closed;
                s.ws_active = false;
                return;
            }

            // Deposit into pending decode buffer (shared with UDP path).
            // Allocate exactly MAX_JPEG_BYTES (one fixed cap — never the
            // attacker-controlled `jpeg_len.max(MAX_JPEG_BYTES)` which is
            // wrong arithmetic and additionally allowed up to MAX bytes
            // even for tiny frames).
            if s.udp_pending_jpeg.len() < jpeg_len {
                if let Some(v) = try_alloc_u8(MAX_JPEG_BYTES) {
                    s.udp_pending_jpeg = v;
                } else {
                    // OOM: drop the frame, tear down the session.
                    s.pending_events |= EVT_WS_DISCONNECT;
                    ws_srv.conns[ci].state = net::TcpState::Closed;
                    s.ws_active = false;
                    return;
                }
            }
            s.udp_pending_jpeg[..jpeg_len]
                .copy_from_slice(&s.ws_rx_buf[jpeg_off..jpeg_off + jpeg_len]);
            s.udp_pending_len = jpeg_len;
            s.udp_pending_w = w;
            s.udp_pending_h = h;
            s.udp_has_pending = true;

            s.ws_frames = s.ws_frames.wrapping_add(1);

            if s.ws_frames == 1 {
                s.pending_events |= EVT_WS_FIRST_FRAME;
                audit_camstream(
                    AuditAction::DataRead,
                    "camstream_first_frame",
                    AuditResult::Success,
                    phi_safe_audit_hash(0, w as u32, h as u32, OP_FIRST_FRAME),
                );
            }
        }
    }

    // Shift out ALL consumed frames in one operation
    if total_consumed > 0 {
        if total_consumed < s.ws_rx_len {
            s.ws_rx_buf.copy_within(total_consumed..s.ws_rx_len, 0);
            s.ws_rx_len -= total_consumed;
        } else {
            s.ws_rx_len = 0;
        }
    }

    // Re-open TCP window only when buffer is reasonably drained.
    // This creates natural backpressure when the guest can't keep up.
    if s.ws_rx_len < MAX_WS_RX_BUF / 2 {
        ws_srv.conns[ci].request_window_update();
        crate::kernel::svc::service_pump(crate::kernel::svc::PumpOrigin::ClientWait);
    }
}

// ── UDP fast-path ─────────────────────────────────────────────────────────────
//
// Protocol v3 — UDP MJPEG with application-level fragmentation:
//   Per datagram: magic(4) + seq_le(2) + width_le(2) + height_le(2) +
//                 frag_total(1) + frag_idx(1) + JPEG payload (or fragment)
//
//   frag_total=1 → single-datagram frame (JPEG payload is complete)
//   frag_total>1 → multi-datagram frame; collect all fragments for a given
//                  seq, reassemble, then decode.  Each fragment is <1400 bytes
//                  to avoid IP fragmentation entirely.
//
// Low-latency design:
//   handle_udp_datagram() runs inside the network poll path — it ONLY copies
//   data into buffers (fast, ~µs).  Actual decode+blit happens in poll_udp(),
//   called from the cooperative scheduler.

/// Max reassembled JPEG from fragments: 1024 × 1386 ≈ 1.35MB
const MAX_FRAG_JPEG: usize = 1024 * 1386;

/// Fragment payload size (must match host `FRAG_PAYLOAD` = 1400 - 14)
const FRAG_PAYLOAD_MAX: usize = 1386;

fn handle_udp_datagram(_port: u16, _src_ip: [u8; 4], payload: &[u8]) {
    if payload.len() < UDP_FRAME_HDR + 2 {
        return;
    }
    if payload[0..4] != MAGIC_V3 {
        return;
    }

    // Safety: state_mut()'s contract (cooperative single-threaded kernel, no retention across yields; pointer installed once by init).
    let Some(s) = (unsafe { state_mut() }) else {
        return;
    };

    let seq = u16::from_le_bytes([payload[4], payload[5]]);
    let w = u16::from_le_bytes([payload[6], payload[7]]) as usize;
    let h = u16::from_le_bytes([payload[8], payload[9]]) as usize;
    let frag_total = u16::from_le_bytes([payload[10], payload[11]]);
    let frag_idx = u16::from_le_bytes([payload[12], payload[13]]);
    let jpeg_data = &payload[UDP_FRAME_HDR..];

    if w == 0 || h == 0 || w > 3840 || h > 2160 {
        return;
    }

    let frame_size = w.saturating_mul(h).saturating_mul(3);
    if frame_size > MAX_FRAME_BYTES {
        return;
    }

    // Reject wire-driven jpeg payloads larger than MAX_JPEG_BYTES BEFORE we
    // touch any allocator.  A datagram whose payload exceeds the cap is
    // either misbehaving or attacker-supplied — drop it.
    if jpeg_data.len() > MAX_JPEG_BYTES {
        return;
    }

    // Log first frame or resolution change
    if s.udp_width != w || s.udp_height != h {
        s.pending_events |= EVT_UDP_RESOLUTION;
    }

    // ── Single-datagram frame (frag_total == 0 or 1) ──────────────────────
    if frag_total <= 1 {
        // First UDP frame on a fresh stream: emit a session-open audit so
        // we have an HIPAA-traceable record of when ingress began.
        if s.udp_frames == 0 && !s.udp_has_pending {
            audit_camstream(
                AuditAction::DataRead,
                "camstream_session_open",
                AuditResult::Success,
                phi_safe_audit_hash(u32::from(seq), w as u32, h as u32, OP_SESSION_OPEN),
            );
        }
        // Ensure pending JPEG buffer is large enough.  Allocate exactly
        // MAX_JPEG_BYTES (fixed cap) — never the attacker-controlled length.
        if s.udp_pending_jpeg.len() < jpeg_data.len() {
            match try_alloc_u8(MAX_JPEG_BYTES) {
                Some(v) => s.udp_pending_jpeg = v,
                None => return, // OOM: drop the datagram
            }
        }
        s.udp_pending_jpeg[..jpeg_data.len()].copy_from_slice(jpeg_data);
        s.udp_pending_len = jpeg_data.len();
        s.udp_pending_seq = seq;
        s.udp_pending_w = w;
        s.udp_pending_h = h;
        s.udp_has_pending = true;
        return;
    }

    // ── Multi-fragment frame ──────────────────────────────────────────────
    // Reject attacker-controlled fragment counts: capping at MAX_FRAG_COUNT
    // bounds reassembly memory at MAX_FRAG_JPEG instead of the
    // 65 535 × 1386 ≈ 91 MB the wire format would otherwise allow.
    if frag_total > MAX_FRAG_COUNT || frag_idx >= MAX_FRAG_COUNT || frag_idx >= frag_total {
        return; // invalid
    }

    // New frame or different seq → reset reassembly
    if s.udp_frag_seq != seq || s.udp_frag_total != frag_total {
        s.udp_frag_seq = seq;
        s.udp_frag_total = frag_total;
        s.udp_frag_received = 0;
        s.udp_frag_pos = 0;
        s.udp_frag_bitmap = [0u64; 16];
        // Ensure fragment buffer is large enough.  Cap reassembly buffer
        // at MAX_FRAG_JPEG and allocate fallibly.
        let needed = (frag_total as usize)
            .saturating_mul(FRAG_PAYLOAD_MAX)
            .min(MAX_FRAG_JPEG);
        if s.udp_frag_buf.len() < needed {
            match try_alloc_u8(needed) {
                Some(v) => s.udp_frag_buf = v,
                None => return,
            }
        }
    }

    // Check for duplicate fragment
    let bm_word = frag_idx as usize / 64;
    let bm_bit = frag_idx as usize % 64;
    if bm_word < 16 && (s.udp_frag_bitmap[bm_word] >> bm_bit) & 1 != 0 {
        return; // already have this fragment
    }

    // Copy fragment data into correct position
    let offset = frag_idx as usize * FRAG_PAYLOAD_MAX;
    let end = offset + jpeg_data.len();
    if end > s.udp_frag_buf.len() {
        return; // buffer overflow protection
    }
    s.udp_frag_buf[offset..end].copy_from_slice(jpeg_data);

    // Mark received — and ONLY count fragments we can actually de-duplicate
    // in the 1024-bit bitmap.  `MAX_FRAG_COUNT` is 1025, so `frag_idx == 1024`
    // (bm_word == 16) passes the guard above but falls outside the
    // `[u64; 16]` bitmap; without folding the increment under `bm_word < 16`
    // a remote peer could replay frag_idx 1024 to inflate `udp_frag_received`
    // (no dedup possible) and force premature reassembly completion with holes
    // — a frame-integrity attack on the camstream UDP port.
    if bm_word < 16 {
        s.udp_frag_bitmap[bm_word] |= 1u64 << bm_bit;
        s.udp_frag_received += 1;
    }

    // Track actual end position for the last fragment (may be shorter)
    if end > s.udp_frag_pos {
        s.udp_frag_pos = end;
    }

    // All fragments received?
    if s.udp_frag_received >= frag_total {
        // Calculate actual JPEG size: (frag_total-1) full fragments + last
        // For simplicity, use the tracked position as total length
        let total_jpeg_len = s.udp_frag_pos;

        // Swap frag_buf and pending_jpeg instead of copying — O(1) pointer swap
        // instead of O(n) memcpy.  The old pending_jpeg becomes the new frag_buf
        // for the next frame, and the reassembled data is now in pending_jpeg.
        core::mem::swap(&mut s.udp_pending_jpeg, &mut s.udp_frag_buf);
        s.udp_pending_len = total_jpeg_len;
        s.udp_pending_seq = seq;
        s.udp_pending_w = w;
        s.udp_pending_h = h;
        s.udp_has_pending = true;

        // Reset fragment state
        s.udp_frag_received = 0;
        s.udp_frag_total = 0;
    }
}

/// NEON-accelerated 2x nearest-neighbor upscale (ARGB u32).
/// Source: `w × h` pixels.  Destination: `(2w) × (2h)` pixels at `fb_ptr`
/// with stride `dst_stride` (in u32s, typically `2*w`).
///
/// Bilinear 2× upscale: each source pixel contributes to a smooth 2×2
/// neighbourhood using per-channel averaging (NEON `urhadd` on .16b lanes).
/// Processes 4 source pixels → 8 destination pixels per NEON iteration.
/// 1920×1080 → 3840×2160 in ~3–4 ms on Cortex-A76.
#[inline(never)]
unsafe fn upscale_2x_neon(src: &[u32], fb_ptr: *mut u32, w: usize, h: usize, dst_stride: usize) {
    for y in 0..h {
        // Safety: y < h keeps src_row inside the w*h-pixel source slice;
        // next_row is row y+1 < h or aliases src_row. Both derive from the
        // live `src` slice.
        let (src_row, next_row) = unsafe {
            let src_row = src.as_ptr().add(y * w);
            let next_row = if y + 1 < h {
                src.as_ptr().add((y + 1) * w)
            } else {
                src_row
            };
            (src_row, next_row)
        };
        // Safety: caller's contract — fb_ptr points at a framebuffer of at
        // least (2h) * dst_stride u32s; (y*2+1)*dst_stride is the last row
        // this fn writes.
        let (dst_row0, dst_row1) = unsafe {
            (
                fb_ptr.add((y * 2) * dst_stride),
                fb_ptr.add((y * 2 + 1) * dst_stride),
            )
        };

        let mut x = 0usize;
        // Need 5 consecutive source pixels per iteration (4 + 1 for right neighbor)
        while x + 4 < w {
            // Safety: ldr reads 16 bytes at src_row/next_row + x — x + 4 < w
            // keeps the shifted [x+1..x+5) window inside the row; stp writes
            // 32 bytes at dst_row + x*2, and (y*2+1)*dst_stride + x*2 + 8 <=
            // 2h * dst_stride by the caller's framebuffer contract. urhadd /
            // zip are register-only; FEAT-free NEON is baseline on aarch64.
            unsafe {
                core::arch::asm!(
                    // Load 4 pixels from current row and 4 shifted by 1 pixel
                    "ldr q0, [{top}]",              // top[x..x+3]
                    "ldr q1, [{top}, #4]",           // top[x+1..x+4]
                    // Load 4 pixels from next row and shifted
                    "ldr q2, [{bot}]",              // bot[x..x+3]
                    "ldr q3, [{bot}, #4]",           // bot[x+1..x+4]
                    // Horizontal average (per-byte = per-channel ARGB)
                    "urhadd v4.16b, v0.16b, v1.16b", // h_avg_top
                    "urhadd v5.16b, v2.16b, v3.16b", // h_avg_bot
                    // Vertical average
                    "urhadd v6.16b, v0.16b, v2.16b", // v_avg
                    // Diagonal average (≈ 4-way)
                    "urhadd v7.16b, v4.16b, v5.16b", // d_avg
                    // Row 0: interleave original pixels with horizontal averages
                    "zip1 v8.4s, v0.4s, v4.4s",
                    "zip2 v9.4s, v0.4s, v4.4s",
                    "stp q8, q9, [{d0}]",
                    // Row 1: interleave vertical averages with diagonal averages
                    "zip1 v10.4s, v6.4s, v7.4s",
                    "zip2 v11.4s, v6.4s, v7.4s",
                    "stp q10, q11, [{d1}]",
                    top = in(reg) src_row.add(x),
                    bot = in(reg) next_row.add(x),
                    d0 = in(reg) dst_row0.add(x * 2),
                    d1 = in(reg) dst_row1.add(x * 2),
                    out("v0") _, out("v1") _, out("v2") _, out("v3") _,
                    out("v4") _, out("v5") _, out("v6") _, out("v7") _,
                    out("v8") _, out("v9") _, out("v10") _, out("v11") _,
                    options(nostack),
                );
            }
            x += 4;
        }
        // Scalar tail — handles last few pixels where shifted load would
        // read past the source row.
        while x < w {
            // Safety: x < w keeps the source reads inside the row (the
            // x+1 neighbor read is guarded, else aliases p/pd); the two
            // destination writes at x*2 / x*2+1 stay inside the caller's
            // framebuffer rows.
            unsafe {
                let p = *src_row.add(x);
                let pr = if x + 1 < w { *src_row.add(x + 1) } else { p };
                let pd = *next_row.add(x);
                let prd = if x + 1 < w { *next_row.add(x + 1) } else { pd };
                // Top-left: original pixel
                *dst_row0.add(x * 2) = p;
                // Top-right: horizontal average
                *dst_row0.add(x * 2 + 1) = avg_argb_u32(p, pr);
                // Bottom-left: vertical average
                *dst_row1.add(x * 2) = avg_argb_u32(p, pd);
                // Bottom-right: 4-way average
                *dst_row1.add(x * 2 + 1) = avg4_argb_u32(p, pr, pd, prd);
            }
            x += 1;
        }
    }
}

/// Per-channel rounding average of two ARGB u32 pixels.
#[inline]
fn avg_argb_u32(a: u32, b: u32) -> u32 {
    // (a + b + 1) / 2 per byte, matching NEON urhadd
    let ab = a.to_le_bytes();
    let bb = b.to_le_bytes();
    u32::from_le_bytes([
        ((u16::from(ab[0]) + u16::from(bb[0]) + 1) >> 1) as u8,
        ((u16::from(ab[1]) + u16::from(bb[1]) + 1) >> 1) as u8,
        ((u16::from(ab[2]) + u16::from(bb[2]) + 1) >> 1) as u8,
        ((u16::from(ab[3]) + u16::from(bb[3]) + 1) >> 1) as u8,
    ])
}

/// Per-channel rounding average of four ARGB u32 pixels.
#[inline]
fn avg4_argb_u32(a: u32, b: u32, c: u32, d: u32) -> u32 {
    let ab = a.to_le_bytes();
    let bb = b.to_le_bytes();
    let cb = c.to_le_bytes();
    let db = d.to_le_bytes();
    u32::from_le_bytes([
        ((u16::from(ab[0]) + u16::from(bb[0]) + u16::from(cb[0]) + u16::from(db[0]) + 2) >> 2)
            as u8,
        ((u16::from(ab[1]) + u16::from(bb[1]) + u16::from(cb[1]) + u16::from(db[1]) + 2) >> 2)
            as u8,
        ((u16::from(ab[2]) + u16::from(bb[2]) + u16::from(cb[2]) + u16::from(db[2]) + 2) >> 2)
            as u8,
        ((u16::from(ab[3]) + u16::from(bb[3]) + u16::from(cb[3]) + u16::from(db[3]) + 2) >> 2)
            as u8,
    ])
}

/// Try VPU-accelerated JPEG decode first; fall back to software.
#[inline]
fn decode_jpeg_argb(
    jpeg: &[u8],
    out: &mut [u32],
    stride: usize,
) -> Result<(usize, usize), crate::kernel::jpeg::JpegError> {
    if hantro_jpeg::is_available() {
        if let Ok(wh) = hantro_jpeg::decode_jpeg_argb(jpeg, out, stride) {
            return Ok(wh);
        }
    }
    jpeg::decode_into_argb(jpeg, out)
}

/// Decode + blit the latest pending UDP JPEG frame.
/// Called from `poll()` — outside the network handler — so it doesn't
/// block incoming packet processing.
///
/// Blit strategy: write frame at native resolution directly into the
/// framebuffer (no upscale).  This avoids the expensive per-pixel scaling
/// loop that would otherwise need to write 8.3M pixels to fill a 4K display
/// from a 720p source.  Result: ~9x fewer volatile writes, dramatically
/// lower blit latency.  The frame appears at its native size, centred.
fn poll_udp(s: &mut CamStreamState) {
    if !s.udp_has_pending {
        return;
    }

    let w = s.udp_pending_w;
    let h = s.udp_pending_h;
    // Defensive cap: dimensions already validated upstream, but recheck so
    // a stray oversized state can never panic the multiplication.
    if w == 0 || h == 0 || w > 3840 || h > 2160 {
        s.udp_has_pending = false;
        return;
    }
    let pixel_count = w.saturating_mul(h);

    // Consume the pending frame
    let jpeg_len = s.udp_pending_len;
    s.udp_has_pending = false;
    if jpeg_len > MAX_JPEG_BYTES {
        return;
    }

    // Audit first decoded UDP frame so the session has a HIPAA-traceable
    // open marker.
    if s.udp_frames == 0 {
        audit_camstream(
            AuditAction::DataRead,
            "camstream_first_frame",
            AuditResult::Success,
            phi_safe_audit_hash(
                u32::from(s.udp_pending_seq),
                w as u32,
                h as u32,
                OP_FIRST_FRAME,
            ),
        );
    }

    // Initialise flush interval on first frame
    if s.udp_flush_interval == 0 {
        let freq = aarch64::counter_frequency_hz();
        s.udp_flush_interval = freq / 60; // match 60fps stream cadence
        s.udp_last_flush_tick = aarch64::counter_value();
        vga::set_defer_scanout_flush(true);
    }

    let decode_start = aarch64::counter_value();

    // ── Detect exact 2× upscale case (e.g. 1080p → 4K) ─────────────
    // When the camera streams at 1080p to a 4K display, decode into a
    // heap buffer then NEON 2× upscale directly into the framebuffer so
    // the video fills the entire screen.
    let (disp_w, disp_h) = vga::display_resolution();
    let is_half_res = w > 0 && h > 0 && disp_w == w * 2 && disp_h == h * 2;

    if is_half_res {
        // Decode into heap buffer at native resolution
        if s.udp_width != w || s.udp_height != h || s.udp_argb_buf.len() < pixel_count {
            s.udp_width = w;
            s.udp_height = h;
            s.udp_frame_size = pixel_count * 4;
            match try_alloc_u32(pixel_count) {
                Some(v) => s.udp_argb_buf = v,
                None => return,
            }
        }
        let decode_result = decode_jpeg_argb(
            &s.udp_pending_jpeg[..jpeg_len],
            &mut s.udp_argb_buf[..pixel_count],
            w,
        );

        if decode_result.is_err() {
            s.pending_events |= EVT_DECODE_FAIL;
        }
        if let Ok((_dw, _dh)) = decode_result {
            let decode_end = aarch64::counter_value();

            // NEON 2× upscale directly into the framebuffer.
            // Use framebuffer_direct_ptr_at which returns the actual stride_px,
            // so the upscale works even when the FB stride is padded (stride > width).
            if let Some((fb_ptr, stride_px)) = vga::framebuffer_direct_ptr_at(0, 0, disp_w, disp_h)
            {
                // Safety: upscale_2x_neon's contract — fb_ptr/stride_px from framebuffer_direct_ptr_at; source is pixel_count long.
                unsafe {
                    upscale_2x_neon(&s.udp_argb_buf[..pixel_count], fb_ptr, w, h, stride_px);
                }
                vga::mark_frame_rendered(0, disp_h);
            } else {
                // Fallback: scaled blit to fill the display
                vga::draw_argb_buffer_scaled(w, h, disp_w, disp_h, &s.udp_argb_buf[..pixel_count]);
            }

            maybe_flush_display(true, &mut s.udp_last_flush_tick, s.udp_flush_interval);

            let blit_end = aarch64::counter_value();
            s.udp_frames = s.udp_frames.wrapping_add(1);
            s.udp_last_seq = s.udp_pending_seq;
            s.udp_last_frame_tick = aarch64::counter_value();

            if s.udp_frames <= 5 || s.udp_frames.is_multiple_of(60) {
                let freq = aarch64::counter_frequency_hz();
                let decode_us = (decode_end.wrapping_sub(decode_start)) * 1_000_000 / freq;
                let blit_us = (blit_end.wrapping_sub(decode_end)) * 1_000_000 / freq;
                s.last_frame_num = s.udp_frames;
                s.last_decode_us = decode_us as u32;
                s.last_blit_us = blit_us as u32;
                s.last_jpeg_sz = jpeg_len as u32;
                s.pending_events |= EVT_CAM_STATS;
            }
        }
        return;
    }

    // ── Zero-copy fast path: decode directly into the handoff framebuffer ──
    // When the video dimensions match the display exactly, we can skip the
    // intermediate argb_buf and the 33 MB memcpy in draw_argb_buffer.
    // Use framebuffer_direct_ptr_at which accepts arbitrary stride (padded or not).
    let direct_fb = vga::framebuffer_direct_ptr_at(0, 0, w, h);

    let decode_result = if let Some((fb_ptr, stride_px)) = direct_fb {
        // Safety: single-threaded kernel; fb_ptr is valid for stride_px * h u32s;
        // we hold exclusive access to the framebuffer through deferred flush mode.
        let fb_len = stride_px * h;
        // Safety: fb_ptr/stride_px came from vga::framebuffer_direct_ptr_at — valid for stride_px*h u32s; we hold the FB exclusively in deferred-flush mode.
        let fb_slice = unsafe { core::slice::from_raw_parts_mut(fb_ptr, fb_len) };
        decode_jpeg_argb(&s.udp_pending_jpeg[..jpeg_len], fb_slice, stride_px)
    } else {
        // Fallback: decode into heap buffer (for centred/scaled video)
        if s.udp_width != w || s.udp_height != h || s.udp_argb_buf.len() < pixel_count {
            s.udp_width = w;
            s.udp_height = h;
            s.udp_frame_size = pixel_count * 4;
            match try_alloc_u32(pixel_count) {
                Some(v) => s.udp_argb_buf = v,
                None => return,
            }
        }
        decode_jpeg_argb(
            &s.udp_pending_jpeg[..jpeg_len],
            &mut s.udp_argb_buf[..pixel_count],
            w,
        )
    };

    if decode_result.is_err() {
        s.pending_events |= EVT_DECODE_FAIL;
    }
    if let Ok((_dw, _dh)) = decode_result {
        let decode_end = aarch64::counter_value();

        if direct_fb.is_some() {
            // Direct path: pixels already in the handoff FB — just update
            // frame counter + dirty-row tracker.  No memcpy needed.
            vga::mark_frame_rendered(0, h);
        } else if w == disp_w && h == disp_h {
            vga::draw_argb_buffer(0, 0, w, h, &s.udp_argb_buf[..pixel_count]);
        } else {
            vga::draw_argb_buffer_scaled(w, h, disp_w, disp_h, &s.udp_argb_buf[..pixel_count]);
        }

        // Rate-limit the expensive GPU DMA transfer to ~60 Hz.
        maybe_flush_display(true, &mut s.udp_last_flush_tick, s.udp_flush_interval);

        let blit_end = aarch64::counter_value();
        s.udp_frames = s.udp_frames.wrapping_add(1);
        s.udp_last_seq = s.udp_pending_seq;
        s.udp_last_frame_tick = aarch64::counter_value();

        // Log latency stats for first 5 frames and then every 60 frames
        if s.udp_frames <= 5 || s.udp_frames.is_multiple_of(60) {
            let freq = aarch64::counter_frequency_hz();
            let decode_us = (decode_end.wrapping_sub(decode_start)) * 1_000_000 / freq;
            let blit_us = (blit_end.wrapping_sub(decode_end)) * 1_000_000 / freq;
            s.last_frame_num = s.udp_frames;
            s.last_decode_us = decode_us as u32;
            s.last_blit_us = blit_us as u32;
            s.last_jpeg_sz = jpeg_len as u32;
            s.pending_events |= EVT_CAM_STATS;
        }
    }
}
