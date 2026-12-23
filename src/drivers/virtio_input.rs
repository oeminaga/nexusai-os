// Virtio-Input driver for QEMU aarch64 virt
//
// Supports virtio-tablet-pci (absolute pointer) and virtio-keyboard-pci.
// Provides raw input events to the kernel for mouse cursor and keyboard handling.
//
// virtio-input device type 18 (PCI device IDs 0x1052).
// Uses two virtqueues:
//   - eventq (0): device → driver, delivers input events
//   - statusq (1): driver → device, LED/feedback (unused here)

extern crate alloc;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use spin::Mutex;

use crate::drivers::carried_keys::{window_guards, CarriedKeys, CLOSING};

/// Full system data-synchronization barrier.
/// Unlike `fence(SeqCst)` which maps to `DMB ISH` (inner-shareable),
/// `DSB SY` ensures all prior stores are committed to the point of
/// coherency system-wide — required for DMA-visible virtqueue memory.
// 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: virtqueue descriptor helper (per-event DMA-visible writes).
#[allow(clippy::inline_always)]
#[inline(always)]
fn dsb_sy() {
    // Safety: DSB SY system barrier, no memory operands — the DMA-visibility ordering the doc comment above requires.
    unsafe {
        core::arch::asm!("dsb sy", options(nostack, preserves_flags));
    }
}

// ── virtio-input event structure (8 bytes) ───────────────────────────────────
#[repr(C)]
#[derive(Copy, Clone, Default)]
pub struct VirtioInputEvent {
    pub ev_type: u16,
    pub code: u16,
    pub value: u32,
}

// Linux input event types
const EV_SYN: u16 = 0x00;
const EV_KEY: u16 = 0x01;
const EV_REL: u16 = 0x02;
const EV_ABS: u16 = 0x03;

// Absolute axis codes
const ABS_X: u16 = 0x00;
const ABS_Y: u16 = 0x01;
const ABS_MT_POSITION_X: u16 = 0x35;
const ABS_MT_POSITION_Y: u16 = 0x36;

// Relative axis codes (for virtio-mouse)
const REL_X: u16 = 0x00;
const REL_Y: u16 = 0x01;
const REL_HWHEEL: u16 = 0x06;
const REL_WHEEL: u16 = 0x08;

// Button codes
const BTN_MISC_FIRST: u16 = 0x100;
const BTN_MISC_LAST: u16 = 0x107;
const BTN_LEFT: u16 = 0x110;
const BTN_RIGHT: u16 = 0x111;
const BTN_MIDDLE: u16 = 0x112;
const BTN_SIDE: u16 = 0x113;
const BTN_EXTRA: u16 = 0x114;
const BTN_FORWARD: u16 = 0x115;
const BTN_BACK: u16 = 0x116;
const BTN_MOUSE_FIRST: u16 = 0x110;
const BTN_MOUSE_LAST: u16 = 0x117;
const BTN_JOYSTICK_FIRST: u16 = 0x120;
const BTN_JOYSTICK_LAST: u16 = 0x12F;
const BTN_GAMEPAD_FIRST: u16 = 0x130;
const BTN_GAMEPAD_LAST: u16 = 0x13F;
const BTN_TOOL_FIRST: u16 = 0x140;
const BTN_TOOL_LAST: u16 = 0x14F;
const BTN_WHEEL_FIRST: u16 = 0x150;
const BTN_WHEEL_LAST: u16 = 0x15F;
const BTN_TRIGGER_HAPPY_FIRST: u16 = 0x2C0;
const BTN_TRIGGER_HAPPY_LAST: u16 = 0x2E7;
const BTN_TOUCH: u16 = 0x14A;
// Linux input key codes are defined up to KEY_MAX (= 0x2ff).
const KEY_CODE_MAX: u16 = 0x02FF;

// ── virtio transport constants ───────────────────────────────────────────────
const VIRTIO_MMIO_START: usize = 0x0A00_0000;
const VIRTIO_MMIO_STRIDE: usize = 0x200;
const VIRTIO_MMIO_SLOTS: usize = 32;

const REG_MAGIC: usize = 0x000;
const REG_VERSION: usize = 0x004;
const REG_DEVICE_ID: usize = 0x008;
const REG_DEVICE_FEATURES: usize = 0x010;
const REG_DEVICE_FEATURES_SEL: usize = 0x014;
const REG_DRIVER_FEATURES: usize = 0x020;
const REG_DRIVER_FEATURES_SEL: usize = 0x024;
const REG_QUEUE_SEL: usize = 0x030;
const REG_QUEUE_NUM_MAX: usize = 0x034;
const REG_QUEUE_NUM: usize = 0x038;
const REG_QUEUE_READY: usize = 0x044;
const REG_QUEUE_NOTIFY: usize = 0x050;
const REG_STATUS: usize = 0x070;
const REG_QUEUE_DESC_LOW: usize = 0x080;
const REG_QUEUE_DESC_HIGH: usize = 0x084;
const REG_QUEUE_DRIVER_LOW: usize = 0x090;
const REG_QUEUE_DRIVER_HIGH: usize = 0x094;
const REG_QUEUE_DEVICE_LOW: usize = 0x0A0;
const REG_QUEUE_DEVICE_HIGH: usize = 0x0A4;

const VIRTIO_MAGIC: u32 = 0x7472_6976;
const VIRTIO_INPUT_DEVICE_ID: u32 = 18;
const VIRTIO_F_VERSION_1: u32 = 1;

const STATUS_ACKNOWLEDGE: u32 = 1;
const STATUS_DRIVER: u32 = 2;
const STATUS_DRIVER_OK: u32 = 4;
const STATUS_FEATURES_OK: u32 = 8;

const VDESC_F_WRITE: u16 = 2;

const QUEUE_SIZE: usize = 64;
const EVENT_BUF_COUNT: usize = QUEUE_SIZE;
const POLL_EVENT_BUDGET: usize = 64;

// ── Virtqueue structures ─────────────────────────────────────────────────────
#[repr(C, align(16))]
struct VirtqDesc {
    addr: u64,
    len: u32,
    flags: u16,
    next: u16,
}

#[repr(C, align(2))]
struct VirtqAvail {
    flags: u16,
    idx: u16,
    ring: [u16; QUEUE_SIZE],
}

#[repr(C)]
struct VirtqUsedElem {
    id: u32,
    len: u32,
}

#[repr(C, align(4))]
struct VirtqUsed {
    flags: u16,
    idx: u16,
    ring: [VirtqUsedElem; QUEUE_SIZE],
}

// ── Per-device state ─────────────────────────────────────────────────────────
struct InputDeviceState {
    base: usize,
    initialized: bool,
    is_pci: bool,
    queue_size: u16,
    queue_notify_off: u16,
    avail_idx: u16,
    used_idx: u16,
}

// Support keyboard + tablet + mouse (+ one spare) so QEMU variants that
// expose both pointer devices still get cursor movement.
const MAX_INPUT_DEVICES: usize = 4;

static mut DEVICES: [InputDeviceState; MAX_INPUT_DEVICES] = [
    InputDeviceState {
        base: 0,
        initialized: false,
        is_pci: false,
        queue_size: 0,
        queue_notify_off: 0,
        avail_idx: 0,
        used_idx: 0,
    },
    InputDeviceState {
        base: 0,
        initialized: false,
        is_pci: false,
        queue_size: 0,
        queue_notify_off: 0,
        avail_idx: 0,
        used_idx: 0,
    },
    InputDeviceState {
        base: 0,
        initialized: false,
        is_pci: false,
        queue_size: 0,
        queue_notify_off: 0,
        avail_idx: 0,
        used_idx: 0,
    },
    InputDeviceState {
        base: 0,
        initialized: false,
        is_pci: false,
        queue_size: 0,
        queue_notify_off: 0,
        avail_idx: 0,
        used_idx: 0,
    },
];
static mut DEVICE_COUNT: usize = 0;
static POLL_IN_PROGRESS: AtomicBool = AtomicBool::new(false);

// Per-device virtqueue storage (aligned for DMA).
#[repr(C, align(4096))]
struct DeviceQueues {
    desc: [VirtqDesc; QUEUE_SIZE],
    avail: VirtqAvail,
    used: VirtqUsed,
    event_bufs: [VirtioInputEvent; EVENT_BUF_COUNT],
}

impl DeviceQueues {
    const fn new() -> Self {
        Self {
            desc: [const {
                VirtqDesc {
                    addr: 0,
                    len: 0,
                    flags: 0,
                    next: 0,
                }
            }; QUEUE_SIZE],
            avail: VirtqAvail {
                flags: 0,
                idx: 0,
                ring: [0; QUEUE_SIZE],
            },
            used: VirtqUsed {
                flags: 0,
                idx: 0,
                ring: [const { VirtqUsedElem { id: 0, len: 0 } }; QUEUE_SIZE],
            },
            event_bufs: [const {
                VirtioInputEvent {
                    ev_type: 0,
                    code: 0,
                    value: 0,
                }
            }; EVENT_BUF_COUNT],
        }
    }
}

static mut DEV_QUEUES: [DeviceQueues; MAX_INPUT_DEVICES] = [
    DeviceQueues::new(),
    DeviceQueues::new(),
    DeviceQueues::new(),
    DeviceQueues::new(),
];

fn flush_cache_range(start: usize, len: usize) {
    if len == 0 {
        return;
    }
    crate::arch::aarch64::flush_data_cache_range(start, start + len);
}

fn sync_queue_for_device(dev_idx: usize) {
    // Safety: dev_idx is a registered device slot (< DEVICE_COUNT); the queue tables are only driven from the single-threaded input poll path on the primary core.
    let queues = unsafe { &DEV_QUEUES[dev_idx] };
    flush_cache_range(
        core::ptr::addr_of!(queues.desc) as usize,
        core::mem::size_of::<[VirtqDesc; QUEUE_SIZE]>(),
    );
    flush_cache_range(
        core::ptr::addr_of!(queues.avail) as usize,
        core::mem::size_of::<VirtqAvail>(),
    );
    flush_cache_range(
        core::ptr::addr_of!(queues.used) as usize,
        core::mem::size_of::<VirtqUsed>(),
    );
    flush_cache_range(
        core::ptr::addr_of!(queues.event_bufs) as usize,
        core::mem::size_of::<[VirtioInputEvent; EVENT_BUF_COUNT]>(),
    );
}

fn sync_used_from_device(dev_idx: usize) {
    // Safety: dev_idx is a registered device slot (< DEVICE_COUNT); the queue tables are only driven from the single-threaded input poll path on the primary core.
    let queues = unsafe { &DEV_QUEUES[dev_idx] };
    flush_cache_range(
        core::ptr::addr_of!(queues.used) as usize,
        core::mem::size_of::<VirtqUsed>(),
    );
}

fn sync_event_from_device(dev_idx: usize, desc_idx: usize) {
    // Safety: dev_idx is a registered device slot (< DEVICE_COUNT); the queue tables are only driven from the single-threaded input poll path on the primary core.
    let queues = unsafe { &DEV_QUEUES[dev_idx] };
    flush_cache_range(
        core::ptr::addr_of!(queues.event_bufs[desc_idx]) as usize,
        core::mem::size_of::<VirtioInputEvent>(),
    );
}

fn sync_reposted_buffer_for_device(dev_idx: usize, desc_idx: usize) {
    // Safety: dev_idx is a registered device slot (< DEVICE_COUNT); the queue tables are only driven from the single-threaded input poll path on the primary core.
    let queues = unsafe { &DEV_QUEUES[dev_idx] };
    flush_cache_range(
        core::ptr::addr_of!(queues.desc[desc_idx]) as usize,
        core::mem::size_of::<VirtqDesc>(),
    );
    flush_cache_range(
        core::ptr::addr_of!(queues.event_bufs[desc_idx]) as usize,
        core::mem::size_of::<VirtioInputEvent>(),
    );
    flush_cache_range(
        core::ptr::addr_of!(queues.avail) as usize,
        core::mem::size_of::<VirtqAvail>(),
    );
}

// ── Global mouse state ───────────────────────────────────────────────────────
#[derive(Copy, Clone)]
pub struct MouseState {
    /// Absolute X position (`0..screen_width`)
    pub x: usize,
    /// Absolute Y position (`0..screen_height`)
    pub y: usize,
    pub buttons: u8, // bit 0 = left, bit 1 = right, bit 2 = middle
    pub screen_w: usize,
    pub screen_h: usize,
    pub has_events: bool,
}

#[derive(Copy, Clone, Default)]
pub struct InputDeviceEventSnapshot {
    pub events: u64,
    pub last_type: u16,
    pub last_code: u16,
    pub last_value: u32,
}

static mut MOUSE: MouseState = MouseState {
    x: 0,
    y: 0,
    buttons: 0,
    screen_w: 640,
    screen_h: 480,
    has_events: false,
};

// Pending absolute values before SYN
static mut PENDING_ABS_X: i32 = -1;
static mut PENDING_ABS_Y: i32 = -1;

// ── Keyboard event ring buffer ───────────────────────────────────────────────

/// A keyboard event: key code + pressed/released.
#[derive(Copy, Clone)]
pub struct KeyEvent {
    pub code: u16, // Linux key code (e.g., KEY_A=30, KEY_ENTER=28)
    pub pressed: bool,
}

const KEY_RING_SIZE: usize = 32;

static mut KEY_RING: [KeyEvent; KEY_RING_SIZE] = [const {
    KeyEvent {
        code: 0,
        pressed: false,
    }
}; KEY_RING_SIZE];
static mut KEY_RING_HEAD: usize = 0; // write index
static mut KEY_RING_TAIL: usize = 0; // read index
static KEY_INPUT_LOCK: Mutex<()> = Mutex::new(());

/// Bitmap tracking which keys are currently held down (up to code 255).
static mut KEY_STATE: [u8; 32] = [0u8; 32]; // 256 bits

/// Software typematic tracker (2026-10-27).  A USB boot-protocol keyboard
/// resends the *identical* report while a key is held, so
/// `usb_hid::diff_keyboard_report` emits exactly one press per physical
/// keystroke, and QEMU's virtio-keyboard never emits `EV_KEY` value=2 repeat
/// events either -- repeat is always the guest's job.  Every real event is
/// fed through `key_repeat::KeyRepeat`, and `service_key_repeat` (called from
/// `poll_key_repeat`) pushes synthesized repeat presses onto the ring, so all
/// consumers (console, editor, pager, wm, `agent_ui`, `_gui`) get repeat.
/// The cadence is converted from `CNTFRQ_EL0` lazily on the first event.
static mut KEY_REPEAT: crate::drivers::key_repeat::KeyRepeat =
    crate::drivers::key_repeat::KeyRepeat::new(0, 0);
static mut KEY_REPEAT_READY: bool = false;

/// Lazily convert the typematic cadence (500 ms delay, 33 ms interval --
/// classic PC typematic defaults) into raw counter ticks.  Caller must hold
/// `KEY_INPUT_LOCK`.
unsafe fn key_repeat_ensure_configured() {
    // Safety: every caller holds KEY_INPUT_LOCK (push_key_event,
    // service_key_repeat), so the statics below are single-writer.
    unsafe {
        if !KEY_REPEAT_READY {
            let freq = crate::arch::aarch64::counter_frequency_hz();
            KEY_REPEAT.configure(freq / 2, freq * 33 / 1000);
            KEY_REPEAT_READY = true;
        }
    }
}

/// One-shot flag: print a confirmation the first time a key event is received.
static mut FIRST_KEY_LOGGED: bool = false;
/// One-shot flag: log a malformed used-ring descriptor only once.
static mut INVALID_DESC_LOGGED: bool = false;
/// One-shot flag: log impossible used-ring backlog only once.
static mut USED_RING_OVERRUN_LOGGED: bool = false;
/// One-shot flag: log malformed used-ring length only once.
static mut INVALID_USED_LEN_LOGGED: bool = false;
/// One-shot flag: log an out-of-range key code only once.
static mut INVALID_KEYCODE_LOGGED: bool = false;
/// One-shot flag: log unsupported relative mouse axis only once.
static mut UNSUPPORTED_REL_AXIS_LOGGED: bool = false;
/// One-shot flag: log unsupported mouse button code only once.
static mut UNSUPPORTED_MOUSE_BUTTON_LOGGED: bool = false;
/// One-shot flag: log invalid screen-size updates only once.
static mut INVALID_SCREEN_SIZE_LOGGED: bool = false;
/// One-shot flag: log unsupported absolute mouse/tablet axis only once.
static mut UNSUPPORTED_ABS_AXIS_LOGGED: bool = false;
/// Number of times the active-check condition is evaluated.
static mut ACTIVE_CHECK_EVAL_COUNT: u64 = 0;
/// Number of times the active-check condition evaluated to true.
static mut ACTIVE_CHECK_TRUE_COUNT: u64 = 0;
static mut MOUSE_REL_EVENT_COUNT: u64 = 0;
static mut MOUSE_ABS_EVENT_COUNT: u64 = 0;
static mut MOUSE_SYN_EVENT_COUNT: u64 = 0;
static mut DEVICE_EVENT_COUNTS: [u64; MAX_INPUT_DEVICES] = [0; MAX_INPUT_DEVICES];
static mut DEVICE_LAST_EVENTS: [VirtioInputEvent; MAX_INPUT_DEVICES] = [VirtioInputEvent {
    ev_type: 0,
    code: 0,
    value: 0,
}; MAX_INPUT_DEVICES];

/// Snapshot counters for diagnostics: `(eval_count, true_count)`.
pub fn keyboard_active_check_stats() -> (u64, u64) {
    let _guard = KEY_INPUT_LOCK.lock();
    // Safety: KEY_INPUT_LOCK is held (guard above); wrapping diagnostic counters.
    unsafe { (ACTIVE_CHECK_EVAL_COUNT, ACTIVE_CHECK_TRUE_COUNT) }
}

/// Snapshot counters for mouse event processing: `(rel, abs, syn)`.
pub fn mouse_event_stats() -> (u64, u64, u64) {
    // Safety: diagnostic counter snapshot on the cooperative single-threaded path.
    unsafe {
        (
            MOUSE_REL_EVENT_COUNT,
            MOUSE_ABS_EVENT_COUNT,
            MOUSE_SYN_EVENT_COUNT,
        )
    }
}

pub fn device_count() -> usize {
    // Safety: written only during single-threaded device probe/init; read-only afterwards.
    unsafe { DEVICE_COUNT }
}

pub fn device_event_snapshots(out: &mut [InputDeviceEventSnapshot]) -> usize {
    // Safety: written only during single-threaded device probe/init; read-only afterwards.
    let count = unsafe { DEVICE_COUNT }
        .min(out.len())
        .min(MAX_INPUT_DEVICES);
    for (idx, slot) in out.iter_mut().take(count).enumerate() {
        // Safety: idx < count <= DEVICE_COUNT; single-threaded diagnostic read of the per-device slots.
        unsafe {
            let event = DEVICE_LAST_EVENTS[idx];
            *slot = InputDeviceEventSnapshot {
                events: DEVICE_EVENT_COUNTS[idx],
                last_type: event.ev_type,
                last_code: event.code,
                last_value: event.value,
            };
        }
    }
    count
}

/// Counter value of the last key / pointer / touch event from any input
/// device (0 = none this boot).  Stamped at the driver, so input a GUI app
/// consumes itself counts too: the scheduled cert check-in's input-idleness
/// gate (Plan D fix round 2, 2026-11-26, review N-2) must not freeze a
/// window someone is using.  `screensaver::record_activity` is only called
/// by the console and WM paths.
static LAST_INPUT_TICKS: AtomicU64 = AtomicU64::new(0);

#[inline]
fn note_input() {
    LAST_INPUT_TICKS.store(crate::arch::aarch64::counter_value(), Ordering::Relaxed);
}

/// See `LAST_INPUT_TICKS`.
pub fn last_input_ticks() -> u64 {
    LAST_INPUT_TICKS.load(Ordering::Relaxed)
}

fn push_key_event(code: u16, pressed: bool) {
    note_input();
    let _guard = KEY_INPUT_LOCK.lock();
    // Safety: KEY_INPUT_LOCK is held (guard above) — all static-mut input state is guarded by it.
    unsafe {
        ACTIVE_CHECK_EVAL_COUNT = ACTIVE_CHECK_EVAL_COUNT.wrapping_add(1);
        if !FIRST_KEY_LOGGED && pressed {
            ACTIVE_CHECK_TRUE_COUNT = ACTIVE_CHECK_TRUE_COUNT.wrapping_add(1);
            FIRST_KEY_LOGGED = true;
            // Status note, not a raw UART write (2026-10-27): the line used to
            // interrupt the operator mid-typing on every fresh boot.  Now it
            // lands in /var/log/console.log and only reaches the UART when
            // `console notices on`.
            crate::kernel::console_log::status_note("nexusai: virtio-keyboard active");
        }
        // Update key-down bitmap BEFORE pushing to ring so that
        // scancode_to_bytes() reads the correct modifier state for this event
        // when it is consumed (rather than the state after all later events).
        if (code as usize) < 256 {
            let byte = (code as usize) / 8;
            let bit = (code as usize) % 8;
            if pressed {
                KEY_STATE[byte] |= 1 << bit;
            } else {
                KEY_STATE[byte] &= !(1 << bit);
            }
        }
        let next_head = (KEY_RING_HEAD + 1) % KEY_RING_SIZE;
        if next_head != KEY_RING_TAIL {
            KEY_RING[KEY_RING_HEAD] = KeyEvent { code, pressed };
            KEY_RING_HEAD = next_head;
            // Feed the typematic tracker ONLY when the event actually landed
            // in the ring (2026-10-27): arming repeat for a press the consumer
            // never saw (ring full → drop) synthesizes repeats of a key that
            // was never typed, and feeding a dropped RELEASE would leave
            // repeat running for a key the consumer still believes is held.
            // Synthesized repeat presses re-enter through push_key_event and
            // are a no-op here (same-code press while tracked), so the cadence
            // is not reset by our own repeats.
            key_repeat_ensure_configured();
            KEY_REPEAT.on_key_event(code, pressed, crate::kernel::metrics::uptime_ticks());
        }
    }
}

/// Emit one synthesized repeat press when the tracked held key is due.
/// Called from `poll_key_repeat` so every poll path (console task, GUI loops,
/// editor/pager pumps) services typematic repeat.  The repeat is a plain
/// *press* event, byte-identical to a real press for all consumers.
fn service_key_repeat() {
    let due = {
        let _guard = KEY_INPUT_LOCK.lock();
        // Safety: KEY_INPUT_LOCK is held; the ring and repeat statics are
        // touched only under this lock.
        unsafe {
            // Repeat flood guard (2026-10-27): skip synthesis while the ring
            // is more than 3/4 full. A held (or phantom-held) key otherwise
            // emits a press every interval even when consumers are not
            // draining (foreground GUI loops poll late), pinning
            // `key_event_pending()` and starving mouse processing. We skip
            // WITHOUT consuming the cadence: `poll_due`'s missed-interval
            // catch-up emits at most one press once the ring drains, so a
            // stall never bursts stale characters.
            let fill = (KEY_RING_HEAD + KEY_RING_SIZE - KEY_RING_TAIL) % KEY_RING_SIZE;
            if fill > (KEY_RING_SIZE * 3) / 4 || !KEY_REPEAT_READY {
                None
            } else if let Some(code) = KEY_REPEAT.tracked_key() {
                let still_down = (code as usize) < 256
                    && (KEY_STATE[(code as usize) / 8] & (1 << ((code as usize) % 8))) != 0;
                KEY_REPEAT.poll_due(crate::kernel::metrics::uptime_ticks(), still_down)
            } else {
                None
            }
        }
    };
    if let Some(code) = due {
        push_key_event(code, true);
    }
}

/// Inject a key event from a non-virtio source (USB-HID) into the shared
/// `KEY_RING` so the rest of the OS (console, GUI) consumes it identically.
pub fn inject_key(code: u16, pressed: bool) {
    push_key_event(code, pressed);
}

/// Inject a relative mouse movement + button state from USB-HID into the
/// shared mouse state (clamped to the screen), so the GUI cursor moves.
pub fn inject_mouse(dx: i32, dy: i32, buttons: u8) {
    let _guard = KEY_INPUT_LOCK.lock();
    // Safety: KEY_INPUT_LOCK is held (guard above) — all static-mut input state is guarded by it.
    unsafe {
        let m = &mut *core::ptr::addr_of_mut!(MOUSE);
        // Only a report that moves or changes a button is activity
        // (cert-sync fix round 3, 2026-11-26, review m-I): a jittery optical
        // mouse streaming zero-delta reports made a kiosk never look idle.
        if dx != 0 || dy != 0 || buttons != m.buttons {
            note_input();
        }
        let w = m.screen_w.max(1);
        let h = m.screen_h.max(1);
        m.x = (m.x as i32 + dx).clamp(0, w as i32 - 1) as usize;
        m.y = (m.y as i32 + dy).clamp(0, h as i32 - 1) as usize;
        m.buttons = buttons;
        m.has_events = true;
        MOUSE_REL_EVENT_COUNT = MOUSE_REL_EVENT_COUNT.wrapping_add(1);
    }
}

/// Previous tip-switch state for the USB touch-digitizer path (one touch
/// device at a time — the gesture engine in wm is single-contact anyway).
static mut TOUCH_TIP_DOWN: bool = false;

/// Inject an absolute touch position from a USB HID digitizer (usage page
/// 0x0D touch monitor). `x_logical`/`y_logical` are in the device's logical
/// units with `x_max`/`y_max` the descriptor's logical maxima (touch monitors
/// declare logical minimum 0). Coordinates are normalized to the 0..32767
/// range the QEMU virtio tablet uses and then go through the same
/// `map_abs_axis_to_screen` mapping, so the touch point lands on the same
/// screen pixel regardless of panel resolution. Tip-down maps to button bit0
/// of the shared MOUSE state, so taps act as left-clicks everywhere
/// immediately; press/move/release transitions additionally feed the wm
/// gesture engine (the same `gui_touch_*` entry points the Python
/// `_gui.touch_*` FFI uses), so swipes and holds work too.
pub fn inject_touch_abs(x_logical: i32, y_logical: i32, x_max: i32, y_max: i32, tip_down: bool) {
    let _guard = KEY_INPUT_LOCK.lock();
    // Safety: KEY_INPUT_LOCK is held (guard above) — all static-mut input state is guarded by it.
    unsafe {
        let m = &mut *core::ptr::addr_of_mut!(MOUSE);
        // Defensive max(1): a descriptor with logical max 0 would divide by
        // zero here; such a panel reports a constant axis anyway.
        let xm = x_max.max(1) as u64;
        let ym = y_max.max(1) as u64;
        let nx = ((x_logical.clamp(0, x_max.max(1)) as u64) * 32767 / xm) as u32;
        let ny = ((y_logical.clamp(0, y_max.max(1)) as u64) * 32767 / ym) as u32;
        let (x, y) = (
            map_abs_axis_to_screen(nx, m.screen_w),
            map_abs_axis_to_screen(ny, m.screen_h),
        );
        // Review m-I (fix round 3): a digitizer streaming unchanged reports
        // is not activity; a move or a tip change is.
        if x != m.x || y != m.y || tip_down != TOUCH_TIP_DOWN {
            note_input();
        }
        m.x = x;
        m.y = y;
        if tip_down {
            m.buttons |= 1;
        } else {
            m.buttons &= !1;
        }
        m.has_events = true;
        MOUSE_ABS_EVENT_COUNT = MOUSE_ABS_EVENT_COUNT.wrapping_add(1);
        let was = TOUCH_TIP_DOWN;
        TOUCH_TIP_DOWN = tip_down;
        let (sx, sy) = (m.x as i32, m.y as i32);
        match (was, tip_down) {
            (false, true) => crate::kernel::wm::gui_touch_down(sx, sy),
            (true, true) => crate::kernel::wm::gui_touch_move(sx, sy),
            (true, false) => {
                crate::kernel::wm::gui_touch_up();
            }
            // Hover (position report without contact): position already
            // updated above; the gesture engine stays untouched.
            (false, false) => {}
        }
    }
}

/// Re-queue a previously-popped key event back onto the ring without touching
/// `KEY_STATE` (it was already updated when the event was first pushed).
/// Used by the GUI session to pass non-shortcut keys through to `cli::poll()`.
pub fn requeue_key_event(ev: KeyEvent) {
    let _guard = KEY_INPUT_LOCK.lock();
    // Safety: KEY_INPUT_LOCK is held (guard above) — all static-mut input state is guarded by it.
    unsafe {
        let next_head = (KEY_RING_HEAD + 1) % KEY_RING_SIZE;
        if next_head != KEY_RING_TAIL {
            KEY_RING[KEY_RING_HEAD] = ev;
            KEY_RING_HEAD = next_head;
        }
    }
}

/// Start a new screen: guard against keys still held from the one before, and
/// drop what was queued for it.  `keep_typed` = an app window: it guards the
/// keys that act on it and keeps the rest, in order, for its text fields.  A
/// panel that asks a question passes `false`: no key pressed before it
/// opened can answer it.
pub fn carried_keys_at_open(keep_typed: bool) -> CarriedKeys {
    // Read what already arrived, the release included.
    poll_all_foreground_gui();
    let carried = CarriedKeys::new(|c| !keep_typed || window_guards(c), is_key_down);
    let queued = {
        let _guard = KEY_INPUT_LOCK.lock();
        // Safety: KEY_INPUT_LOCK is held (guard above).
        unsafe { (KEY_RING_HEAD + KEY_RING_SIZE - KEY_RING_TAIL) % KEY_RING_SIZE }
    };
    for _ in 0..queued {
        let Some(ev) = pop_key_event() else { break };
        if keep_typed && !CLOSING.contains(&ev.code) && !carried.holds(ev.code) {
            requeue_key_event(ev);
        }
    }
    carried
}

/// The guard of the app window in front (NXUI or the Python `gui` toolkit).
/// Both read keys through `_gui.pop_key`, so there is one, not one each.
static WINDOW_KEYS: Mutex<Option<CarriedKeys>> = Mutex::new(None);

/// An app window opens: see [`carried_keys_at_open`].  `any_key` = a view that
/// any key closes, guarded like a panel.
pub fn window_keys_at_open(any_key: bool) {
    let carried = carried_keys_at_open(!any_key);
    *WINDOW_KEYS.lock() = Some(carried);
}

/// [`pop_key_event`] for app windows: without the keys carried over.
pub fn pop_window_key_event() -> Option<KeyEvent> {
    let mut keys = WINDOW_KEYS.lock();
    let Some(keys) = keys.as_mut() else {
        return pop_key_event();
    };
    while let Some(ev) = pop_key_event() {
        if !keys.swallows(ev.code, ev.pressed) {
            return Some(ev);
        }
    }
    keys.queue_empty(is_key_down);
    None
}

/// Pop the next key event from the ring buffer.
/// Returns None if no events are pending.
pub fn pop_key_event() -> Option<KeyEvent> {
    let _guard = KEY_INPUT_LOCK.lock();
    // Safety: KEY_INPUT_LOCK is held (guard above) — all static-mut input state is guarded by it.
    unsafe {
        if KEY_RING_TAIL == KEY_RING_HEAD {
            return None;
        }
        let ev = KEY_RING[KEY_RING_TAIL];
        KEY_RING_TAIL = (KEY_RING_TAIL + 1) % KEY_RING_SIZE;
        Some(ev)
    }
}

/// Check whether a key is currently pressed (by Linux key code).
pub fn is_key_down(code: u16) -> bool {
    if (code as usize) >= 256 {
        return false;
    }
    let _guard = KEY_INPUT_LOCK.lock();
    // Safety: KEY_INPUT_LOCK is held (guard above) — all static-mut input state is guarded by it.
    unsafe {
        let byte = (code as usize) / 8;
        let bit = (code as usize) % 8;
        (KEY_STATE[byte] & (1 << bit)) != 0
    }
}

/// Returns `true` if there are pending key events without consuming them.
pub fn peek_key_event() -> bool {
    let _guard = KEY_INPUT_LOCK.lock();
    // Safety: KEY_INPUT_LOCK is held (guard above) — all static-mut input state is guarded by it.
    unsafe { KEY_RING_TAIL != KEY_RING_HEAD }
}

// ── Linux scancode constants ─────────────────────────────────────────────────
const SC_ESC: u16 = 1;
const SC_BACKSPACE: u16 = 14;
const SC_TAB: u16 = 15;
const SC_ENTER: u16 = 28;
const SC_LCTRL: u16 = 29;
const SC_LSHIFT: u16 = 42;
const SC_RSHIFT: u16 = 54;
const SC_LALT: u16 = 56;
const SC_CAPS: u16 = 58;
const SC_RCTRL: u16 = 97;
const SC_RALT: u16 = 100;
const SC_UP: u16 = 103;
const SC_LEFT: u16 = 105;
const SC_RIGHT: u16 = 106;
const SC_DOWN: u16 = 108;
const SC_HOME: u16 = 102;
const SC_END: u16 = 107;
const SC_DELETE: u16 = 111;

/// US QWERTY: scancode → (`normal_char`, `shifted_char`).
static KEYMAP: [(u16, u8, u8); 47] = [
    (2, b'1', b'!'),
    (3, b'2', b'@'),
    (4, b'3', b'#'),
    (5, b'4', b'$'),
    (6, b'5', b'%'),
    (7, b'6', b'^'),
    (8, b'7', b'&'),
    (9, b'8', b'*'),
    (10, b'9', b'('),
    (11, b'0', b')'),
    (12, b'-', b'_'),
    (13, b'=', b'+'),
    (16, b'q', b'Q'),
    (17, b'w', b'W'),
    (18, b'e', b'E'),
    (19, b'r', b'R'),
    (20, b't', b'T'),
    (21, b'y', b'Y'),
    (22, b'u', b'U'),
    (23, b'i', b'I'),
    (24, b'o', b'O'),
    (25, b'p', b'P'),
    (26, b'[', b'{'),
    (27, b']', b'}'),
    (30, b'a', b'A'),
    (31, b's', b'S'),
    (32, b'd', b'D'),
    (33, b'f', b'F'),
    (34, b'g', b'G'),
    (35, b'h', b'H'),
    (36, b'j', b'J'),
    (37, b'k', b'K'),
    (38, b'l', b'L'),
    (39, b';', b':'),
    (40, b'\'', b'"'),
    (41, b'`', b'~'),
    (43, b'\\', b'|'),
    (44, b'z', b'Z'),
    (45, b'x', b'X'),
    (46, b'c', b'C'),
    (47, b'v', b'V'),
    (48, b'b', b'B'),
    (49, b'n', b'N'),
    (50, b'm', b'M'),
    (51, b',', b'<'),
    (52, b'.', b'>'),
    (53, b'/', b'?'),
];

static mut CAPS_LOCK_ON: bool = false;
static mut NUM_LOCK_ON: bool = true; // numpad → digits by default

/// HID keyboard LED bitmap reflecting current lock state: bit0=NumLock,
/// bit1=CapsLock, bit2=ScrollLock. Used by the USB driver to drive the LEDs
/// via `SET_REPORT` so the physical lock LEDs stay in sync.
pub fn keyboard_led_state() -> u8 {
    let mut led = 0u8;
    // Safety: static-mut input state is only written under KEY_INPUT_LOCK; this is a snapshot read on the cooperative single-threaded path.
    unsafe {
        if NUM_LOCK_ON {
            led |= 1 << 0;
        }
        if CAPS_LOCK_ON {
            led |= 1 << 1;
        }
    }
    led
}

/// The printable character a key EVENT produces, for GUI text input.
///
/// This is the `_gui.key_char()` backend.  It differs from
/// `scancode_to_bytes` in two ways that matter to a GUI script:
///
///  * it answers only for PRESS events.  `pop_key_event()` is a consuming pop
///    from a single shared ring, so a GUI script is the only consumer of the
///    events it takes -- which makes it the only thing that can advance the
///    Caps Lock state.  `scancode_to_bytes` toggles that state as a side
///    effect, so calling it on a key RELEASE would toggle a second time and
///    invert Caps Lock.  Gating on `pressed` here keeps Caps Lock working
///    inside generated GUI apps without exposing that trap to the script.
///  * it returns only a printable character; control bytes and VT100 escape
///    sequences become `None` (see `key_char::printable_from_bytes`).
///
/// Shift is already shared: `scancode_to_bytes` reads the same
/// `is_key_down` modifier state that `_gui.is_key_down()` exposes.
pub fn scancode_to_char(code: u16, pressed: bool) -> Option<u8> {
    if !pressed {
        return None;
    }
    let (buf, len) = scancode_to_bytes(code)?;
    super::key_char::printable_from_bytes(buf, len)
}

/// Byte produced by a key-press event for CLI consumption.
/// Encodes printable chars, Enter (\r), Backspace (0x7f), Tab (\t), Escape (0x1b),
/// and arrow/Home/End/Delete as their standard VT100 escape sequences.
///
/// Returns a small array (up to 4 bytes) and the count.
pub fn scancode_to_bytes(code: u16) -> Option<([u8; 4], usize)> {
    let shift = is_key_down(SC_LSHIFT) || is_key_down(SC_RSHIFT);
    let ctrl = is_key_down(SC_LCTRL) || is_key_down(SC_RCTRL);

    // Toggle Caps Lock state
    if code == SC_CAPS {
        // Safety: static-mut input state is only written under KEY_INPUT_LOCK; this is a snapshot read on the cooperative single-threaded path.
        unsafe {
            CAPS_LOCK_ON = !CAPS_LOCK_ON;
        }
        return None;
    }
    // Toggle Num Lock state (evdev KEY_NUMLOCK = 69)
    if code == 69 {
        // Safety: static-mut input state is only written under KEY_INPUT_LOCK; this is a snapshot read on the cooperative single-threaded path.
        unsafe {
            NUM_LOCK_ON = !NUM_LOCK_ON;
        }
        return None;
    }

    // Keypad (evdev KP codes). Digits/'.' obey Num Lock; operators always emit.
    {
        let kp_digit = match code {
            82 => Some(b'0'),
            79 => Some(b'1'),
            80 => Some(b'2'),
            81 => Some(b'3'),
            75 => Some(b'4'),
            76 => Some(b'5'),
            77 => Some(b'6'),
            71 => Some(b'7'),
            72 => Some(b'8'),
            73 => Some(b'9'),
            83 => Some(b'.'),
            _ => None,
        };
        if let Some(d) = kp_digit {
            // Safety: static-mut input state is only written under KEY_INPUT_LOCK; this is a snapshot read on the cooperative single-threaded path.
            if unsafe { NUM_LOCK_ON } {
                return Some(([d, 0, 0, 0], 1));
            }
            return None; // Num Lock off → navigation (not wired to console)
        }
        match code {
            98 => return Some(([b'/', 0, 0, 0], 1)),  // KP /
            55 => return Some(([b'*', 0, 0, 0], 1)),  // KP *
            74 => return Some(([b'-', 0, 0, 0], 1)),  // KP -
            78 => return Some(([b'+', 0, 0, 0], 1)),  // KP +
            96 => return Some(([b'\r', 0, 0, 0], 1)), // KP Enter
            _ => {}
        }
    }

    match code {
        SC_ENTER     => return Some(([b'\r', 0, 0, 0], 1)),
        SC_BACKSPACE => return Some(([0x7f, 0, 0, 0], 1)),
        SC_TAB       => return Some(([b'\t', 0, 0, 0], 1)),
        SC_ESC       => return Some(([0x1b, 0, 0, 0], 1)),
        // Arrow keys as VT100: ESC [ A/B/C/D
        SC_UP    => return Some(([0x1b, b'[', b'A', 0], 3)),
        SC_DOWN  => return Some(([0x1b, b'[', b'B', 0], 3)),
        SC_RIGHT => return Some(([0x1b, b'[', b'C', 0], 3)),
        SC_LEFT  => return Some(([0x1b, b'[', b'D', 0], 3)),
        SC_HOME  => return Some(([0x1b, b'[', b'H', 0], 3)),
        SC_END   => return Some(([0x1b, b'[', b'F', 0], 3)),
        SC_DELETE => return Some(([0x1b, b'[', b'3', b'~'], 4)),
        57 /* space */ => return Some(([b' ', 0, 0, 0], 1)),
        _ => {}
    }

    // Ctrl+letter → control character (Ctrl+A=1, Ctrl+C=3, etc.)
    if ctrl {
        for &(sc, lo, _) in &KEYMAP {
            if sc == code && lo.is_ascii_lowercase() {
                return Some(([lo - b'a' + 1, 0, 0, 0], 1));
            }
        }
        return None;
    }

    // Printable character lookup
    // Safety: static-mut input state is only written under KEY_INPUT_LOCK; this is a snapshot read on the cooperative single-threaded path.
    let caps = unsafe { CAPS_LOCK_ON };
    for &(sc, lo, hi) in &KEYMAP {
        if sc == code {
            let mut use_upper = shift;
            if lo.is_ascii_lowercase() && caps {
                use_upper = !use_upper;
            }
            let ch = if use_upper { hi } else { lo };
            return Some(([ch, 0, 0, 0], 1));
        }
    }

    None
}

// ── MMIO helpers ─────────────────────────────────────────────────────────────
fn mmio_read(base: usize, offset: usize) -> u32 {
    // Safety: base is a probed virtio-input device's MMIO window; offset is a virtio-mmio register offset (virtio spec 4.2.2).
    unsafe { core::ptr::read_volatile((base + offset) as *const u32) }
}

fn mmio_write(base: usize, offset: usize, value: u32) {
    // Safety: base is a probed virtio-input device's MMIO window; offset is a virtio-mmio register offset (virtio spec 4.2.2).
    unsafe { core::ptr::write_volatile((base + offset) as *mut u32, value) }
}

// ── Public API ───────────────────────────────────────────────────────────────

/// Set the screen dimensions for coordinate mapping.
pub fn set_screen_size(w: usize, h: usize) {
    // Safety: single-threaded init path; screen/mouse statics only.
    unsafe {
        if w == 0 || h == 0 {
            if !INVALID_SCREEN_SIZE_LOGGED {
                INVALID_SCREEN_SIZE_LOGGED = true;
                let mut uart = crate::drivers::uart::Uart::new();
                uart.write_line("nexusai: virtio-input ignored invalid screen size");
            }
            return;
        }
        MOUSE.screen_w = w;
        MOUSE.screen_h = h;
        if MOUSE_REL_EVENT_COUNT == 0 && MOUSE_ABS_EVENT_COUNT == 0 && MOUSE.x == 0 && MOUSE.y == 0
        {
            MOUSE.x = w / 2;
            MOUSE.y = h / 2;
        }
        if MOUSE.x >= w {
            MOUSE.x = w.saturating_sub(1);
        }
        if MOUSE.y >= h {
            MOUSE.y = h.saturating_sub(1);
        }
    }
}

/// Get current mouse state (absolute position + buttons).
pub fn mouse_state() -> MouseState {
    // Safety: static-mut input state is only written under KEY_INPUT_LOCK; this is a snapshot read on the cooperative single-threaded path.
    unsafe { MOUSE }
}

/// Whether at least one key event is waiting in the ring (peek, no consume).
/// Used by the GUI idle doze to wake immediately on buffered input.
pub fn key_event_pending() -> bool {
    // Safety: static-mut input state is only written under KEY_INPUT_LOCK; this is a snapshot read on the cooperative single-threaded path.
    unsafe { KEY_RING_HEAD != KEY_RING_TAIL }
}

/// Poll all initialized input devices for new events.
/// Call this periodically (e.g., in the GUI event loop).
pub fn poll() {
    poll_internal(false);
    poll_key_repeat();
}

/// Poll input devices from the foreground GUI path.
///
/// This variant intentionally bypasses the foreground-session guard used by
/// background polling so widget loops can consume pointer/key events directly.
pub fn poll_foreground_gui() {
    poll_internal(true);
    poll_key_repeat();
}

/// Poll EVERY input source: the virtio queues (QEMU) and, when a USB-HID
/// device is online, the xHCI interrupt endpoints.
///
/// GUI frame paths and blocking widget loops MUST use this instead of
/// `poll()`: while a foreground GUI app blocks inside `app.run()` (or a Rust
/// dialog loop spins), the main loop — the usual home of `usb_xhci::poll()` —
/// is parked, so these calls are the only place USB HID reports get drained.
/// On real RK3588 hardware there is no virtio-input, making the USB poll the
/// sole source of mouse/keyboard events.
pub fn poll_all() {
    poll_internal(false);
    poll_usb_hid();
    poll_key_repeat();
}

/// Foreground-GUI variant of [`poll_all`] (bypasses the foreground-session
/// guard, like [`poll_foreground_gui`]).
pub fn poll_all_foreground_gui() {
    poll_internal(true);
    poll_usb_hid();
    poll_key_repeat();
}

#[inline]
fn poll_usb_hid() {
    #[cfg(any(
        feature = "usb-host",
        feature = "board-orangepi-5-ultra",
        feature = "board-orangepi-ai-station"
    ))]
    {
        crate::drivers::usb_xhci::poll();
        crate::drivers::usb_ohci::poll();
    }
}

struct PollGuard;

impl PollGuard {
    #[inline]
    fn try_acquire() -> Option<Self> {
        if POLL_IN_PROGRESS
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_ok()
        {
            Some(Self)
        } else {
            None
        }
    }
}

impl Drop for PollGuard {
    #[inline]
    fn drop(&mut self) {
        POLL_IN_PROGRESS.store(false, Ordering::Release);
    }
}

/// Typematic repeat is serviced by the poll paths rather than by consumers so
/// each of them (background console task, foreground GUI loops, editor/pager
/// pumps) generates held-key repeats, also when the foreground-session guard
/// in `poll_internal` skipped the device rings.
///
/// Always AFTER the devices were read (2026-12-22): it ran first before, so
/// after a stretch with no poll a release still waiting in the device queue
/// counted as "held for over 500 ms" and one press nobody made was added.
fn poll_key_repeat() {
    let Some(_poll_guard) = PollGuard::try_acquire() else {
        return;
    };
    if crate::arch::aarch64::get_core_id() == 0 {
        service_key_repeat();
    }
}

fn poll_internal(allow_foreground: bool) {
    // Never allow nested/re-entrant ring walking. If a caller re-enters while
    // polling is active, skip this pass and let the active walker complete.
    let Some(_poll_guard) = PollGuard::try_acquire() else {
        return;
    };

    // The input rings are global mutable state; keep polling on the primary
    // core only to avoid cross-core descriptor/index races.
    if crate::arch::aarch64::get_core_id() != 0 {
        return;
    }

    // Foreground GUI sessions process input directly through GUI bindings.
    // Skipping background virtio polling here prevents concurrent consumers
    // from stealing events or perturbing ring state during widget loops.
    if !allow_foreground && crate::kernel::python::foreground_gui_session_active() {
        return;
    }

    // Safety: single-threaded cooperative kernel; no concurrent access.
    let count = unsafe { DEVICE_COUNT.min(MAX_INPUT_DEVICES) };
    let mut remaining = POLL_EVENT_BUDGET;
    for dev_idx in 0..count {
        if remaining == 0 {
            break;
        }
        let processed = poll_device(dev_idx, remaining);
        remaining = remaining.saturating_sub(processed);
    }
}

fn poll_device(dev_idx: usize, budget: usize) -> usize {
    // Safety: single-threaded cooperative kernel; no concurrent access.
    let state = unsafe { &mut DEVICES[dev_idx] };
    if !state.initialized {
        return 0;
    }
    let queue_size = state.queue_size as usize;
    if queue_size == 0 || queue_size > QUEUE_SIZE {
        return 0;
    }

    // Safety: dev_idx is a registered device slot (< DEVICE_COUNT); the queue tables are only driven from the single-threaded input poll path on the primary core.
    let queues = unsafe { &mut DEV_QUEUES[dev_idx] };
    sync_used_from_device(dev_idx);
    // Safety: volatile read of the device-written used.idx of a live, synced queue (virtio spec 2.6.8).
    let used_idx = unsafe { core::ptr::read_volatile(&raw const queues.used.idx) };

    // If the device reports more completed entries than the queue can hold,
    // the ring state is inconsistent/corrupted. Resync instead of walking
    // potentially stale entries.
    let pending = used_idx.wrapping_sub(state.used_idx) as usize;
    if pending > queue_size {
        // Safety: single-threaded poll path; diagnostic latch statics.
        unsafe {
            if !USED_RING_OVERRUN_LOGGED {
                USED_RING_OVERRUN_LOGGED = true;
                let mut uart = crate::drivers::uart::Uart::new();
                uart.write_line("nexusai: virtio-input resynced corrupted used ring");
            }
        }
        state.used_idx = used_idx;
        return 0;
    }

    let mut processed = 0usize;
    while state.used_idx != used_idx && processed < budget {
        let ring_idx = (state.used_idx as usize) % queue_size;
        // Volatile read: used.ring[ring_idx].id was written by the device
        // asynchronously; a plain read would let the compiler/CPU return a
        // cached (stale) zero, causing the event to be silently discarded.
        let desc_idx =
            // Safety: volatile read of device-written used-ring fields of the live synced queue (virtio spec 2.6.8).
            unsafe { core::ptr::read_volatile(core::ptr::addr_of!(queues.used.ring[ring_idx].id)) }
                as usize;
        // Safety: volatile read of device-written used-ring fields of the live synced queue (virtio spec 2.6.8).
        let used_len = unsafe {
            core::ptr::read_volatile(core::ptr::addr_of!(queues.used.ring[ring_idx].len))
        };

        if desc_idx < queue_size && desc_idx < EVENT_BUF_COUNT {
            // Some virtio-input implementations report used.len = 0 even for
            // valid events. Treat only non-zero short lengths as malformed.
            if used_len != 0 && used_len < core::mem::size_of::<VirtioInputEvent>() as u32 {
                // Safety: single-threaded poll path; diagnostic latch statics.
                unsafe {
                    if !INVALID_USED_LEN_LOGGED {
                        INVALID_USED_LEN_LOGGED = true;
                        let mut uart = crate::drivers::uart::Uart::new();
                        uart.write_line("nexusai: virtio-input ignored short used entry");
                    }
                }
                state.used_idx = state.used_idx.wrapping_add(1);
                processed += 1;
                continue;
            }
            // Volatile struct read: each field of event_bufs[desc_idx] was
            // written by the device before used.idx was bumped.  Without a
            // volatile copy the compiler may keep a stale all-zero struct on
            // the stack (ev_type=EV_SYN=0), silently discarding key events.
            sync_event_from_device(dev_idx, desc_idx);
            // Safety: volatile struct read of the event buffer after sync_event_from_device; desc_idx bounds-checked above.
            let event = unsafe {
                core::ptr::read_volatile(core::ptr::addr_of!(queues.event_bufs[desc_idx]))
            };
            // Safety: single-threaded poll path; per-device diagnostic slots.
            unsafe {
                DEVICE_EVENT_COUNTS[dev_idx] = DEVICE_EVENT_COUNTS[dev_idx].wrapping_add(1);
                DEVICE_LAST_EVENTS[dev_idx] = event;
            }
            process_event(event);

            // Re-post the buffer for the device to fill again.
            // Per-field volatile writes ensure each store is emitted;
            // DSB SY ensures global visibility before publishing avail.idx.
            // Safety: re-posting this queue's own descriptor (desc_idx bounds-checked); write_desc_fields carries the DMA-visible per-field contract.
            unsafe {
                write_desc_fields(
                    &raw mut queues.desc[desc_idx],
                    &raw const queues.event_bufs[desc_idx] as u64,
                    core::mem::size_of::<VirtioInputEvent>() as u32,
                    VDESC_F_WRITE,
                    0,
                );
            }

            let avail_slot = (state.avail_idx as usize) % queue_size;
            // Safety: volatile avail-ring publish of the desc slot (avail_slot = avail_idx % queue_size).
            unsafe {
                core::ptr::write_volatile(&raw mut queues.avail.ring[avail_slot], desc_idx as u16);
            }
            dsb_sy();
            state.avail_idx = state.avail_idx.wrapping_add(1);
            // Safety: volatile publish of avail.idx; dsb_sy() below orders it after the ring writes.
            unsafe {
                core::ptr::write_volatile(&raw mut queues.avail.idx, state.avail_idx);
            }
            sync_reposted_buffer_for_device(dev_idx, desc_idx);

            // Notify device
            if state.is_pci {
                // For PCI, write queue index to notify offset
                // (handled via PCI notify BAR if available)
                notify_pci(dev_idx);
            } else {
                mmio_write(state.base, REG_QUEUE_NOTIFY, 0);
            }
        } else {
            // Safety: single-threaded poll path; diagnostic latch static.
            unsafe {
                if !INVALID_DESC_LOGGED {
                    INVALID_DESC_LOGGED = true;
                    let mut uart = crate::drivers::uart::Uart::new();
                    uart.write_line("nexusai: virtio-input ignored invalid used descriptor");
                }
            }
        }

        state.used_idx = state.used_idx.wrapping_add(1);
        processed += 1;
    }

    processed
}

fn notify_pci(dev_idx: usize) {
    // Safety: single-threaded cooperative kernel.
    let state = unsafe { &DEVICES[dev_idx] };
    if !state.is_pci {
        return;
    }
    // Safety: PCI_INPUT_DEVICES is populated at single-threaded probe;
    // notify_addr is the device's doorbell MMIO address from its notify
    // capability.
    unsafe {
        if let Some(ref pci_dev) = PCI_INPUT_DEVICES[dev_idx] {
            if let Some(notify_addr) = pci_dev.get_notify_addr(state.queue_notify_off) {
                core::ptr::write_volatile(notify_addr as *mut u16, 0); // queue 0
            }
        }
    }
}

static mut PCI_INPUT_DEVICES: [Option<crate::drivers::pci::VirtioPciDevice>; MAX_INPUT_DEVICES] =
    [None, None, None, None];

fn map_abs_axis_to_screen(value: u32, screen_extent: usize) -> usize {
    if screen_extent == 0 {
        return 0;
    }
    let max_coord = screen_extent.saturating_sub(1);
    let value = (value as i32).clamp(0, 32767) as u64;
    let coord = (value.saturating_mul(screen_extent as u64) / 32768) as usize;
    coord.min(max_coord)
}

fn is_non_keyboard_button(code: u16) -> bool {
    (BTN_MISC_FIRST..=BTN_MISC_LAST).contains(&code)
        || (BTN_MOUSE_FIRST..=BTN_MOUSE_LAST).contains(&code)
        || (BTN_JOYSTICK_FIRST..=BTN_JOYSTICK_LAST).contains(&code)
        || (BTN_GAMEPAD_FIRST..=BTN_GAMEPAD_LAST).contains(&code)
        || (BTN_TOOL_FIRST..=BTN_TOOL_LAST).contains(&code)
        || (BTN_WHEEL_FIRST..=BTN_WHEEL_LAST).contains(&code)
        || (BTN_TRIGGER_HAPPY_FIRST..=BTN_TRIGGER_HAPPY_LAST).contains(&code)
}

fn process_event(event: VirtioInputEvent) {
    // EV_SYN frames every report; only real events count, and a zero
    // relative motion is no event (fix round 3, review m-I).
    if event.ev_type != EV_SYN && !(event.ev_type == EV_REL && event.value == 0) {
        note_input();
    }
    // Safety: single-threaded cooperative kernel; no concurrent access.
    unsafe {
        match event.ev_type {
            EV_ABS => match event.code {
                ABS_X | ABS_MT_POSITION_X => {
                    PENDING_ABS_X = event.value as i32;
                    MOUSE.x = map_abs_axis_to_screen(event.value, MOUSE.screen_w);
                    MOUSE.has_events = true;
                    MOUSE_ABS_EVENT_COUNT = MOUSE_ABS_EVENT_COUNT.wrapping_add(1);
                }
                ABS_Y | ABS_MT_POSITION_Y => {
                    PENDING_ABS_Y = event.value as i32;
                    MOUSE.y = map_abs_axis_to_screen(event.value, MOUSE.screen_h);
                    MOUSE.has_events = true;
                    MOUSE_ABS_EVENT_COUNT = MOUSE_ABS_EVENT_COUNT.wrapping_add(1);
                }
                _ => {
                    if !UNSUPPORTED_ABS_AXIS_LOGGED {
                        UNSUPPORTED_ABS_AXIS_LOGGED = true;
                        let mut uart = crate::drivers::uart::Uart::new();
                        uart.write_line(&alloc::format!(
                            "nexusai: virtio-input ignored unsupported absolute axis code={} value={}",
                            event.code, event.value
                        ));
                    }
                }
            },
            EV_REL => {
                let mut changed = false;
                match event.code {
                    REL_X => {
                        let new_x = MOUSE.x as i32 + event.value as i32;
                        let max_x = MOUSE.screen_w.saturating_sub(1) as i32;
                        MOUSE.x = new_x.clamp(0, max_x) as usize;
                        changed = true;
                    }
                    REL_Y => {
                        let new_y = MOUSE.y as i32 + event.value as i32;
                        let max_y = MOUSE.screen_h.saturating_sub(1) as i32;
                        MOUSE.y = new_y.clamp(0, max_y) as usize;
                        changed = true;
                    }
                    // Scroll-wheel events (REL_WHEEL/REL_HWHEEL) are
                    // intentionally ignored by the current GUI path; do not
                    // mark mouse motion pending.
                    _ => {}
                }
                if !changed
                    && event.code != REL_WHEEL
                    && event.code != REL_HWHEEL
                    && !UNSUPPORTED_REL_AXIS_LOGGED
                {
                    UNSUPPORTED_REL_AXIS_LOGGED = true;
                    let mut uart = crate::drivers::uart::Uart::new();
                    uart.write_line(&alloc::format!(
                        "nexusai: virtio-input ignored unsupported relative axis code={} value={}",
                        event.code,
                        event.value
                    ));
                }
                if changed {
                    MOUSE.has_events = true;
                    MOUSE_REL_EVENT_COUNT = MOUSE_REL_EVENT_COUNT.wrapping_add(1);
                }
            }
            EV_KEY => {
                let pressed = event.value != 0;
                let mut consumed_as_mouse = true;
                match event.code {
                    BTN_LEFT | BTN_TOUCH => {
                        if pressed {
                            MOUSE.buttons |= 1;
                        } else {
                            MOUSE.buttons &= !1;
                        }
                    }
                    BTN_RIGHT => {
                        if pressed {
                            MOUSE.buttons |= 2;
                        } else {
                            MOUSE.buttons &= !2;
                        }
                    }
                    BTN_MIDDLE => {
                        if pressed {
                            MOUSE.buttons |= 4;
                        } else {
                            MOUSE.buttons &= !4;
                        }
                    }
                    BTN_SIDE | BTN_EXTRA | BTN_FORWARD | BTN_BACK => {
                        // Extended mouse buttons are currently unsupported.
                        if !UNSUPPORTED_MOUSE_BUTTON_LOGGED {
                            UNSUPPORTED_MOUSE_BUTTON_LOGGED = true;
                            let mut uart = crate::drivers::uart::Uart::new();
                            uart.write_line(&alloc::format!(
                                "nexusai: virtio-input ignored unsupported mouse button code={} value={}",
                                event.code, event.value
                            ));
                        }
                    }
                    _ if is_non_keyboard_button(event.code) => {
                        // Pointer, tablet, wheel, gamepad, and trigger-button
                        // EV_KEY events are device metadata, not CLI keyboard input.
                    }
                    _ => {
                        consumed_as_mouse = false;
                        // Keyboard key event — only keep codes that fit the
                        // 256-bit key-state bitmap used by downstream input
                        // consumers; higher Linux key codes are ignored.
                        if event.code <= 255 {
                            push_key_event(event.code, pressed);
                        } else if event.code > KEY_CODE_MAX && !INVALID_KEYCODE_LOGGED {
                            INVALID_KEYCODE_LOGGED = true;
                            let mut uart = crate::drivers::uart::Uart::new();
                            uart.write_line("nexusai: virtio-input ignored invalid key code");
                        }
                    }
                }
                if consumed_as_mouse {
                    MOUSE.has_events = true;
                }
            }
            EV_SYN => {
                // Commit pending absolute coordinates on SYN
                if PENDING_ABS_X >= 0 {
                    // QEMU tablet reports 0..32767 for absolute position
                    MOUSE.x = map_abs_axis_to_screen(PENDING_ABS_X as u32, MOUSE.screen_w);
                    PENDING_ABS_X = -1;
                }
                if PENDING_ABS_Y >= 0 {
                    MOUSE.y = map_abs_axis_to_screen(PENDING_ABS_Y as u32, MOUSE.screen_h);
                    PENDING_ABS_Y = -1;
                }
                MOUSE.has_events = true;
                MOUSE_SYN_EVENT_COUNT = MOUSE_SYN_EVENT_COUNT.wrapping_add(1);
            }
            _ => {}
        }
    }
}

// ── Initialization ───────────────────────────────────────────────────────────

/// Initialize all discoverable virtio-input devices (MMIO + PCI).
pub fn init() {
    let mut uart = crate::drivers::uart::Uart::new();
    uart.write_line("nexusai: virtio-input init starting");

    // Scan MMIO slots for virtio-input devices (device_id == 18)
    for index in 0..VIRTIO_MMIO_SLOTS {
        let base = VIRTIO_MMIO_START + index * VIRTIO_MMIO_STRIDE;
        let magic = mmio_read(base, REG_MAGIC);
        if magic != VIRTIO_MAGIC {
            continue;
        }
        let version = mmio_read(base, REG_VERSION);
        let device_id = mmio_read(base, REG_DEVICE_ID);
        if version == 2 && device_id == VIRTIO_INPUT_DEVICE_ID {
            uart.write_line(&alloc::format!(
                "nexusai: found virtio-input MMIO at slot {index}"
            ));
            if init_mmio_device(base) {
                uart.write_line("nexusai: virtio-input MMIO device initialized");
            }
        }
    }

    // Scan PCI for virtio-input devices (vendor 0x1AF4, device 0x1052).
    // HVF-unsafe (PCI ECAM ISV=0 trap); compiled out under qemu-hvf, where the
    // virtio-mmio slot scan above is the only discovery path.
    #[cfg(not(feature = "qemu-hvf"))]
    crate::drivers::pci::enumerate_devices(|dev| {
        if dev.vendor_id == 0x1AF4 && dev.device_id == 0x1052 {
            // Safety: single-threaded cooperative kernel.
            let count = unsafe { DEVICE_COUNT };
            if count < MAX_INPUT_DEVICES {
                uart.write_line("nexusai: found virtio-input PCI");
                if let Some(virtio_pci) = crate::drivers::pci::VirtioPciDevice::new_silent(dev) {
                    virtio_pci.enable_device();
                    if let Some(common_base) = virtio_pci.get_common_cfg_base() {
                        if init_pci_device(common_base, count, &virtio_pci) {
                            // Safety: single-threaded cooperative kernel.
                            unsafe {
                                PCI_INPUT_DEVICES[count] = Some(virtio_pci);
                            }
                            uart.write_line("nexusai: virtio-input PCI device initialized");
                        } else {
                            uart.write_line(
                                "nexusai: virtio-input PCI device init_pci_device FAILED",
                            );
                        }
                    } else {
                        uart.write_line("nexusai: virtio-input PCI: no common_cfg BAR — get_common_cfg_base FAILED");
                    }
                } else {
                    uart.write_line("nexusai: virtio-input PCI: VirtioPciDevice::new FAILED");
                }
            }
        }
        true // continue scanning
    });

    // Safety: single-threaded cooperative kernel.
    let count = unsafe { DEVICE_COUNT };
    uart.write_line(&alloc::format!(
        "nexusai: virtio-input: {count} device(s) found"
    ));
}

fn init_mmio_device(base: usize) -> bool {
    // Safety: single-threaded cooperative kernel.
    let dev_idx = unsafe { DEVICE_COUNT };
    if dev_idx >= MAX_INPUT_DEVICES {
        return false;
    }

    // Reset
    mmio_write(base, REG_STATUS, 0);
    mmio_write(base, REG_STATUS, STATUS_ACKNOWLEDGE);
    mmio_write(base, REG_STATUS, STATUS_ACKNOWLEDGE | STATUS_DRIVER);

    // Negotiate features — just need VERSION_1
    mmio_write(base, REG_DEVICE_FEATURES_SEL, 1);
    let features_hi = mmio_read(base, REG_DEVICE_FEATURES);
    if (features_hi & VIRTIO_F_VERSION_1) == 0 {
        return false;
    }
    mmio_write(base, REG_DRIVER_FEATURES_SEL, 0);
    mmio_write(base, REG_DRIVER_FEATURES, 0);
    mmio_write(base, REG_DRIVER_FEATURES_SEL, 1);
    mmio_write(base, REG_DRIVER_FEATURES, VIRTIO_F_VERSION_1);

    mmio_write(
        base,
        REG_STATUS,
        STATUS_ACKNOWLEDGE | STATUS_DRIVER | STATUS_FEATURES_OK,
    );
    let status = mmio_read(base, REG_STATUS);
    if (status & STATUS_FEATURES_OK) == 0 {
        return false;
    }

    // Init eventq (queue 0)
    mmio_write(base, REG_QUEUE_SEL, 0);
    let max_size = mmio_read(base, REG_QUEUE_NUM_MAX) as usize;
    if max_size < 2 {
        return false;
    }
    let q_size = core::cmp::min(QUEUE_SIZE, max_size);
    mmio_write(base, REG_QUEUE_NUM, q_size as u32);

    // Safety: dev_idx is a registered device slot (< DEVICE_COUNT); the queue tables are only driven from the single-threaded input poll path on the primary core.
    let queues = unsafe { &mut DEV_QUEUES[dev_idx] };

    let desc_addr = &raw const queues.desc[0] as u64;
    let avail_addr = &raw const queues.avail as u64;
    let used_addr = &raw const queues.used as u64;

    mmio_write(base, REG_QUEUE_DESC_LOW, desc_addr as u32);
    mmio_write(base, REG_QUEUE_DESC_HIGH, (desc_addr >> 32) as u32);
    mmio_write(base, REG_QUEUE_DRIVER_LOW, avail_addr as u32);
    mmio_write(base, REG_QUEUE_DRIVER_HIGH, (avail_addr >> 32) as u32);
    mmio_write(base, REG_QUEUE_DEVICE_LOW, used_addr as u32);
    mmio_write(base, REG_QUEUE_DEVICE_HIGH, (used_addr >> 32) as u32);

    // Pre-fill eventq with buffers BEFORE enabling the queue.
    // This ensures descriptors are fully visible when the device observes
    // the queue as ready.
    populate_event_buffers(dev_idx, q_size);

    mmio_write(base, REG_QUEUE_READY, 1);

    mmio_write(
        base,
        REG_STATUS,
        STATUS_ACKNOWLEDGE | STATUS_DRIVER | STATUS_FEATURES_OK | STATUS_DRIVER_OK,
    );

    // Safety: single-threaded cooperative kernel.
    unsafe {
        DEVICES[dev_idx] = InputDeviceState {
            base,
            initialized: true,
            is_pci: false,
            queue_size: q_size as u16,
            queue_notify_off: 0,
            avail_idx: queues.avail.idx,
            used_idx: queues.used.idx,
        };
        DEVICE_COUNT += 1;
    }
    true
}

fn init_pci_device(
    common_base: usize,
    dev_idx: usize,
    pci_dev: &crate::drivers::pci::VirtioPciDevice,
) -> bool {
    use crate::drivers::pci::{
        VIRTIO_PCI_COMMON_DF, VIRTIO_PCI_COMMON_DFSELECT, VIRTIO_PCI_COMMON_GF,
        VIRTIO_PCI_COMMON_GFSELECT, VIRTIO_PCI_COMMON_Q_AVAILHI, VIRTIO_PCI_COMMON_Q_AVAILLO,
        VIRTIO_PCI_COMMON_Q_DESCHI, VIRTIO_PCI_COMMON_Q_DESCLO, VIRTIO_PCI_COMMON_Q_ENABLE,
        VIRTIO_PCI_COMMON_Q_NOFF, VIRTIO_PCI_COMMON_Q_SELECT, VIRTIO_PCI_COMMON_Q_SIZE,
        VIRTIO_PCI_COMMON_Q_USEDHI, VIRTIO_PCI_COMMON_Q_USEDLO, VIRTIO_PCI_COMMON_STATUS,
    };

    fn pci_write_u8(base: usize, offset: usize, val: u8) {
        // Safety: base is the device's virtio PCI common-config BAR window; offset per virtio spec 4.1.4.3.
        unsafe { core::ptr::write_volatile((base + offset) as *mut u8, val) }
    }

    fn pci_write_u16(base: usize, offset: usize, val: u16) {
        // Safety: base is the device's virtio PCI common-config BAR window; offset per virtio spec 4.1.4.3.
        unsafe { core::ptr::write_volatile((base + offset) as *mut u16, val) }
    }

    fn pci_write_u32(base: usize, offset: usize, val: u32) {
        // Safety: base is the device's virtio PCI common-config BAR window; offset per virtio spec 4.1.4.3.
        unsafe { core::ptr::write_volatile((base + offset) as *mut u32, val) }
    }

    fn pci_read_u8(base: usize, offset: usize) -> u8 {
        // Safety: base is the device's virtio PCI common-config BAR window; offset per virtio spec 4.1.4.3.
        unsafe { core::ptr::read_volatile((base + offset) as *const u8) }
    }

    fn pci_read_u16(base: usize, offset: usize) -> u16 {
        // Safety: base is the device's virtio PCI common-config BAR window; offset per virtio spec 4.1.4.3.
        unsafe { core::ptr::read_volatile((base + offset) as *const u16) }
    }

    fn pci_read_u32(base: usize, offset: usize) -> u32 {
        // Safety: base is the device's virtio PCI common-config BAR window; offset per virtio spec 4.1.4.3.
        unsafe { core::ptr::read_volatile((base + offset) as *const u32) }
    }

    if dev_idx >= MAX_INPUT_DEVICES {
        return false;
    }

    // Reset
    pci_write_u8(common_base, VIRTIO_PCI_COMMON_STATUS, 0);
    pci_write_u8(
        common_base,
        VIRTIO_PCI_COMMON_STATUS,
        STATUS_ACKNOWLEDGE as u8,
    );
    pci_write_u8(
        common_base,
        VIRTIO_PCI_COMMON_STATUS,
        (STATUS_ACKNOWLEDGE | STATUS_DRIVER) as u8,
    );

    // Negotiate features
    pci_write_u32(common_base, VIRTIO_PCI_COMMON_DFSELECT, 1);
    let features_hi = pci_read_u32(common_base, VIRTIO_PCI_COMMON_DF);
    if (features_hi & VIRTIO_F_VERSION_1) == 0 {
        return false;
    }
    pci_write_u32(common_base, VIRTIO_PCI_COMMON_GFSELECT, 0);
    pci_write_u32(common_base, VIRTIO_PCI_COMMON_GF, 0);
    pci_write_u32(common_base, VIRTIO_PCI_COMMON_GFSELECT, 1);
    pci_write_u32(common_base, VIRTIO_PCI_COMMON_GF, VIRTIO_F_VERSION_1);

    pci_write_u8(
        common_base,
        VIRTIO_PCI_COMMON_STATUS,
        (STATUS_ACKNOWLEDGE | STATUS_DRIVER | STATUS_FEATURES_OK) as u8,
    );
    let status = pci_read_u8(common_base, VIRTIO_PCI_COMMON_STATUS);
    if (u32::from(status) & STATUS_FEATURES_OK) == 0 {
        return false;
    }

    // Init eventq (queue 0)
    pci_write_u16(common_base, VIRTIO_PCI_COMMON_Q_SELECT, 0);
    let max_size = pci_read_u16(common_base, VIRTIO_PCI_COMMON_Q_SIZE) as usize;
    if max_size < 2 {
        return false;
    }
    let queue_notify_off = pci_read_u16(common_base, VIRTIO_PCI_COMMON_Q_NOFF);
    let q_size = core::cmp::min(QUEUE_SIZE, max_size);
    pci_write_u16(common_base, VIRTIO_PCI_COMMON_Q_SIZE, q_size as u16);

    // Safety: dev_idx is a registered device slot (< DEVICE_COUNT); the queue tables are only driven from the single-threaded input poll path on the primary core.
    let queues = unsafe { &mut DEV_QUEUES[dev_idx] };

    let desc_addr = &raw const queues.desc[0] as u64;
    let avail_addr = &raw const queues.avail as u64;
    let used_addr = &raw const queues.used as u64;

    pci_write_u32(common_base, VIRTIO_PCI_COMMON_Q_DESCLO, desc_addr as u32);
    pci_write_u32(
        common_base,
        VIRTIO_PCI_COMMON_Q_DESCHI,
        (desc_addr >> 32) as u32,
    );
    pci_write_u32(common_base, VIRTIO_PCI_COMMON_Q_AVAILLO, avail_addr as u32);
    pci_write_u32(
        common_base,
        VIRTIO_PCI_COMMON_Q_AVAILHI,
        (avail_addr >> 32) as u32,
    );
    pci_write_u32(common_base, VIRTIO_PCI_COMMON_Q_USEDLO, used_addr as u32);
    pci_write_u32(
        common_base,
        VIRTIO_PCI_COMMON_Q_USEDHI,
        (used_addr >> 32) as u32,
    );

    // Pre-fill eventq with buffers BEFORE enabling the queue.
    // This ensures descriptors are fully committed (DSB SY) when the
    // device first observes the queue after Q_ENABLE.
    populate_event_buffers(dev_idx, q_size);

    pci_write_u16(common_base, VIRTIO_PCI_COMMON_Q_ENABLE, 1);

    pci_write_u8(
        common_base,
        VIRTIO_PCI_COMMON_STATUS,
        (STATUS_ACKNOWLEDGE | STATUS_DRIVER | STATUS_FEATURES_OK | STATUS_DRIVER_OK) as u8,
    );

    // Kick queue 0 so the device knows buffers are available.
    if let Some(notify_addr) = pci_dev.get_notify_addr(queue_notify_off) {
        // Safety: notify_addr comes from the device's notify capability (get_notify_addr) — a valid MMIO doorbell address.
        unsafe {
            core::ptr::write_volatile(notify_addr as *mut u16, 0);
        }
    }

    // Safety: single-threaded cooperative kernel.
    unsafe {
        DEVICES[dev_idx] = InputDeviceState {
            base: common_base,
            initialized: true,
            is_pci: true,
            queue_size: q_size as u16,
            queue_notify_off,
            avail_idx: queues.avail.idx,
            used_idx: queues.used.idx,
        };
        DEVICE_COUNT += 1;
    }
    true
}

/// Write a single `VirtqDesc` using per-field volatile stores.
/// This avoids LLVM lowering a whole-struct `write_volatile` to a
/// non-volatile memcpy, which can be reordered or elided.
// 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: virtqueue descriptor helper (per-event DMA-visible writes).
#[allow(clippy::inline_always)]
#[inline(always)]
unsafe fn write_desc_fields(desc: *mut VirtqDesc, addr: u64, len: u32, flags: u16, next: u16) {
    // Safety: caller guarantees desc points to a live, writable VirtqDesc in
    // the queue's descriptor table (DMA-shared, volatile per field so LLVM
    // cannot lower this to a non-volatile memcpy).
    unsafe {
        core::ptr::write_volatile(core::ptr::addr_of_mut!((*desc).addr), addr);
        core::ptr::write_volatile(core::ptr::addr_of_mut!((*desc).len), len);
        core::ptr::write_volatile(core::ptr::addr_of_mut!((*desc).flags), flags);
        core::ptr::write_volatile(core::ptr::addr_of_mut!((*desc).next), next);
    }
}

fn populate_event_buffers(dev_idx: usize, q_size: usize) {
    // Safety: dev_idx is a registered device slot (< DEVICE_COUNT); the queue tables are only driven from the single-threaded input poll path on the primary core.
    let queues = unsafe { &mut DEV_QUEUES[dev_idx] };
    let buf_count = core::cmp::min(q_size, EVENT_BUF_COUNT);

    for i in 0..buf_count {
        let buf_addr = core::ptr::addr_of!(queues.event_bufs[i]) as u64;
        // Safety: populating this queue's own descriptors during single-threaded init; write_desc_fields carries the DMA contract.
        unsafe {
            write_desc_fields(
                &raw mut queues.desc[i],
                buf_addr,
                core::mem::size_of::<VirtioInputEvent>() as u32,
                VDESC_F_WRITE,
                0,
            );
            core::ptr::write_volatile(&raw mut queues.avail.ring[i], i as u16);
        }
    }
    // DSB SY: ensure all descriptor + ring writes are globally visible
    // before we publish avail.idx.
    dsb_sy();
    // Safety: volatile publish of avail.idx after the dsb_sy() above ordered all descriptor/ring writes.
    unsafe {
        core::ptr::write_volatile(&raw mut queues.avail.idx, buf_count as u16);
    }
    // Ensure queue memory is committed to coherency point before Q_ENABLE or
    // DRIVER_OK lets the device fetch descriptors and write event buffers.
    sync_queue_for_device(dev_idx);
}

/// Returns true if at least one input device was found and initialized.
pub fn is_available() -> bool {
    // Safety: written only during single-threaded device probe/init; read-only afterwards.
    unsafe { DEVICE_COUNT > 0 }
}
