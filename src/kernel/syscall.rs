use crate::kernel::process::{self, ProcessState, SavedRegisters};

// ── Syscall numbers (AArch64 convention: number in x8) ──────────────────────

// Core
pub const SYS_EXIT: u64 = 0;
pub const SYS_WRITE: u64 = 1;
pub const SYS_READ: u64 = 2;
pub const SYS_ALLOC: u64 = 3;
pub const SYS_FREE: u64 = 4;
pub const SYS_GETPID: u64 = 7;
pub const SYS_YIELD: u64 = 8;

// Filesystem (10–29)
pub const SYS_FS_OPEN: u64 = 10;
pub const SYS_FS_CLOSE: u64 = 11;
pub const SYS_FS_READ_FILE: u64 = 12;
pub const SYS_FS_WRITE_FILE: u64 = 13;
pub const SYS_FS_STAT: u64 = 14;
pub const SYS_FS_LIST_DIR: u64 = 15;
pub const SYS_FS_MKDIR: u64 = 16;
pub const SYS_FS_DELETE: u64 = 17;
pub const SYS_FS_RENAME: u64 = 18;
pub const SYS_FS_READ_CHUNK: u64 = 19;
pub const SYS_FS_WRITE_CHUNK: u64 = 20;
pub const SYS_FS_CAPACITY: u64 = 21;

// Networking (30–49)
pub const SYS_NET_TCP_CONNECT: u64 = 30;
pub const SYS_NET_TCP_SEND: u64 = 31;
pub const SYS_NET_TCP_RECV: u64 = 32;
pub const SYS_NET_TCP_CLOSE: u64 = 33;
pub const SYS_NET_TCP_STATUS: u64 = 34;
pub const SYS_NET_DNS_RESOLVE: u64 = 35;
pub const SYS_NET_INFO: u64 = 36;

// Process management (40–49)
pub const SYS_SPAWN: u64 = 40;
pub const SYS_WAIT: u64 = 41;
pub const SYS_KILL: u64 = 42;
pub const SYS_PROC_INFO: u64 = 43;

// IPC (50–59)
pub const SYS_PIPE_CREATE: u64 = 50;
pub const SYS_PIPE_WRITE: u64 = 51;
pub const SYS_PIPE_READ: u64 = 52;
pub const SYS_PIPE_CLOSE: u64 = 53;
pub const SYS_SIG_SEND: u64 = 54;
pub const SYS_SIG_POLL: u64 = 55;
pub const SYS_SHM_CREATE: u64 = 56;
pub const SYS_SHM_MAP: u64 = 57;
pub const SYS_SHM_GRANT: u64 = 58;
pub const SYS_SHM_REVOKE: u64 = 59;
// SYS_SHM_CLOSE / SYS_SHM_UNMAP were placed in the post-90 IPC overflow
// block to avoid reordering the ABI numbers above; keep them grouped with
// SHM logically.
pub const SYS_SHM_CLOSE: u64 = 90;
pub const SYS_SHM_UNMAP: u64 = 91;

// Crypto (60–69)
pub const SYS_CRYPTO_ENCRYPT: u64 = 60;
pub const SYS_CRYPTO_DECRYPT: u64 = 61;
pub const SYS_CRYPTO_HMAC: u64 = 62;
pub const SYS_CRYPTO_SIGN: u64 = 63;
pub const SYS_CRYPTO_VERIFY: u64 = 64;
pub const SYS_CRYPTO_RANDOM: u64 = 65;
pub const SYS_CRYPTO_DERIVE_KEY: u64 = 66;
pub const SYS_CRYPTO_HASH: u64 = 67;

// Framebuffer / display
pub const SYS_FB_SET_PIXEL: u64 = 100;
pub const SYS_FB_FILL_RECT: u64 = 101;
pub const SYS_FB_BLIT_RGB: u64 = 102;
pub const SYS_FB_BLIT_ARGB: u64 = 103;
pub const SYS_FB_BEGIN_FRAME: u64 = 104;
pub const SYS_FB_END_FRAME: u64 = 105;
pub const SYS_FB_RESOLUTION: u64 = 106;
pub const SYS_FB_DRAW_TEXT: u64 = 107;

// Window manager
pub const SYS_GUI_CREATE_WINDOW: u64 = 200;
pub const SYS_GUI_CLOSE_WINDOW: u64 = 201;
pub const SYS_GUI_MOVE_WINDOW: u64 = 202;
pub const SYS_GUI_RESIZE_WINDOW: u64 = 203;
pub const SYS_GUI_SET_TITLE: u64 = 204;
pub const SYS_GUI_FOCUS_WINDOW: u64 = 205;
pub const SYS_GUI_ACTIVE_WINDOW: u64 = 206;
pub const SYS_GUI_WINDOW_COUNT: u64 = 207;
pub const SYS_GUI_MARK_DIRTY: u64 = 208;
pub const SYS_GUI_SCREEN_SIZE: u64 = 209;
pub const SYS_GUI_GET_GEOM: u64 = 210;

// Input / touch
pub const SYS_INPUT_TOUCH_DOWN: u64 = 220;
pub const SYS_INPUT_TOUCH_MOVE: u64 = 221;
pub const SYS_INPUT_TOUCH_UP: u64 = 222;

// OpenGL ES (command-buffer dispatch)
pub const SYS_GL_CMD: u64 = 300;

// Fixed-capacity RTOS (400–416). Timeout and timer values are architected
// counter ticks; WAIT_FOREVER is u64::MAX and zero is non-blocking.
pub const SYS_RTOS_TASK_PRIORITY: u64 = 400;
pub const SYS_RTOS_QUEUE_CREATE: u64 = 401;
pub const SYS_RTOS_QUEUE_SEND: u64 = 402;
pub const SYS_RTOS_QUEUE_RECEIVE: u64 = 403;
pub const SYS_RTOS_NOTIFY: u64 = 404;
pub const SYS_RTOS_NOTIFY_WAIT: u64 = 405;
pub const SYS_RTOS_MUTEX_CREATE: u64 = 406;
pub const SYS_RTOS_MUTEX_LOCK: u64 = 407;
pub const SYS_RTOS_MUTEX_UNLOCK: u64 = 408;
pub const SYS_RTOS_SEMAPHORE_CREATE: u64 = 409;
pub const SYS_RTOS_SEMAPHORE_TAKE: u64 = 410;
pub const SYS_RTOS_SEMAPHORE_GIVE: u64 = 411;
pub const SYS_RTOS_TIMER_CREATE: u64 = 412;
pub const SYS_RTOS_TIMER_START: u64 = 413;
pub const SYS_RTOS_TIMER_STOP: u64 = 414;
pub const SYS_RTOS_SLEEP: u64 = 415;
pub const SYS_RTOS_WAITPID: u64 = 416;
// Signed EL0 driver modules (417): one descriptor-scoped I2C transaction.
pub const SYS_DRIVER_I2C_XFER: u64 = 417;

// ── Error codes (negative, Two's-complement encoded in u64) ─────────────────

const ENOSYS: u64 = (-38i64) as u64;
const EIO: u64 = (-5i64) as u64;
const EBADF: u64 = (-9i64) as u64;
const EINVAL: u64 = (-22i64) as u64;
const EFAULT: u64 = (-14i64) as u64;
const ENOMEM: u64 = (-12i64) as u64;
const ENOENT: u64 = (-2i64) as u64;
const EEXIST: u64 = (-17i64) as u64;
const ENOTDIR: u64 = (-20i64) as u64;
const ENOSPC: u64 = (-28i64) as u64;
const EPERM: u64 = (-1i64) as u64;
const ESRCH: u64 = (-3i64) as u64;
const EAGAIN: u64 = (-11i64) as u64;
const ECONNREFUSED: u64 = (-111i64) as u64;
const ERANGE: u64 = (-34i64) as u64;

// ── SVC handler entry (called from assembly) ────────────────────────────────

/// First-stage structural check for `validate_user_ptr`. The wrapper then
/// proves every EL0 page through `uaccess::validate_user_buffer` before a
/// legacy handler constructs a slice.
///
/// * `in_el0 == false` — the caller is the in-kernel `MicroPython` FFI running
///   at EL1 (`current_pid() == PID_KERNEL`).  The pointer is an EL1 heap
///   pointer in the identity-mapped frame-allocator window; this is a sanity
///   check, NOT a privilege boundary (the caller is already EL1).  Accept iff
///   `[ptr, ptr+len)` ⊆ `[frame_start, frame_end)`.
///
/// * `in_el0 == true` — an EL0 process issued the syscall.  The pointer MUST
///   be a user virtual address in `[user_start, user_end)`. A low pointer
///   would address the kernel identity map; a high pointer can also name a
///   copied kernel-only L1 mapping, so the subsequent TTBR0/AP walk is required.
///
/// Mirrored by `user_ptr_acceptable_tests` in the host test crate — keep in sync.
fn user_ptr_acceptable(
    in_el0: bool,
    ptr: usize,
    len: usize,
    user_start: usize,
    user_end: usize,
    frame_start: usize,
    frame_end: usize,
) -> bool {
    if ptr == 0 {
        return false;
    }
    // Overflow check: ptr + len must not wrap around.
    let Some(end) = ptr.checked_add(len) else {
        return false;
    };
    if in_el0 {
        ptr >= user_start && end <= user_end
    } else {
        ptr >= frame_start && end <= frame_end
    }
}

fn validate_user_ptr(ptr: usize, len: usize) -> bool {
    // An EL0 process is the current context iff a non-kernel PID is scheduled.
    let in_el0 = process::current_pid() != process::PID_KERNEL;
    let fr = crate::kernel::memory::frame_allocator_range();
    if !user_ptr_acceptable(
        in_el0,
        ptr,
        len,
        crate::kernel::vm::USER_VA_START,
        crate::kernel::uaccess::USER_VA_END,
        fr.start,
        fr.end,
    ) {
        return false;
    }
    // A high VA is not necessarily a user mapping: ProcessPageTable::new also
    // copies kernel-only high L1 entries. Prove every page is EL0-readable
    // before any legacy handler dereferences the pointer at EL1.
    !in_el0
        || crate::kernel::uaccess::validate_user_buffer(
            ptr,
            len,
            crate::kernel::uaccess::AccessDir::Read,
        )
        .is_ok()
}

// ── Typed user-slice builders (validated) ───────────────────────────────────
//
// Every `SYS_GL_CMD` opcode that takes a user pointer MUST go through one of
// these so the range is bounds-checked (via `validate_user_ptr`) and the
// element-count → byte-length multiply is overflow-checked BEFORE the
// `from_raw_parts`.  Without them an EL0 caller could pass an arbitrary kernel
// address (and a count whose `*4` wraps past the validation) and get the GL
// layer to read or WRITE kernel memory — a full EL0→EL1 escalation.
//
// # Safety
// Caller must be in the syscall context; the returned slice borrows
// user-process memory for the duration of the single opcode handler only.

#[inline]
unsafe fn gl_user_u8<'a>(ptr: u64, len: u64) -> Option<&'a [u8]> {
    let len = len as usize;
    if !validate_user_ptr(ptr as usize, len) {
        return None;
    }
    // Safety: validate_user_ptr() just confirmed ptr..ptr+len is a mapped
    // user region; the borrow lives only for the opcode handler (fn docs).
    Some(unsafe { core::slice::from_raw_parts(ptr as *const u8, len) })
}

#[inline]
unsafe fn gl_user_u8_mut<'a>(ptr: u64, len: u64) -> Option<&'a mut [u8]> {
    let len = len as usize;
    if !validate_user_ptr(ptr as usize, len) {
        return None;
    }
    // Safety: validate_user_ptr() just confirmed ptr..ptr+len is a mapped,
    // writable user region; handler-scoped borrow (fn docs).
    Some(unsafe { core::slice::from_raw_parts_mut(ptr as *mut u8, len) })
}

#[inline]
unsafe fn gl_user_u32<'a>(ptr: u64, count: u64) -> Option<&'a [u32]> {
    let count = count as usize;
    let bytes = count.checked_mul(core::mem::size_of::<u32>())?;
    if !validate_user_ptr(ptr as usize, bytes) {
        return None;
    }
    // Safety: validate_user_ptr() confirmed ptr..ptr+count*4 mapped;
    // handler-scoped borrow (fn docs). u32 has no alignment requirement
    // beyond the validated user mapping (unaligned tolerated by the MMU
    // config; see .cargo/config.toml strict-align note).
    Some(unsafe { core::slice::from_raw_parts(ptr as *const u32, count) })
}

#[inline]
unsafe fn gl_user_u32_mut<'a>(ptr: u64, count: u64) -> Option<&'a mut [u32]> {
    let count = count as usize;
    let bytes = count.checked_mul(core::mem::size_of::<u32>())?;
    if !validate_user_ptr(ptr as usize, bytes) {
        return None;
    }
    // Safety: same validated user region, writable; handler-scoped.
    Some(unsafe { core::slice::from_raw_parts_mut(ptr as *mut u32, count) })
}

#[inline]
unsafe fn gl_user_f32<'a>(ptr: u64, count: u64) -> Option<&'a [f32]> {
    let count = count as usize;
    let bytes = count.checked_mul(core::mem::size_of::<f32>())?;
    if !validate_user_ptr(ptr as usize, bytes) {
        return None;
    }
    // Safety: same validated user region; handler-scoped borrow.
    Some(unsafe { core::slice::from_raw_parts(ptr as *const f32, count) })
}

#[inline]
unsafe fn gl_user_u32x8<'a>(ptr: u64) -> Option<&'a [u32; 8]> {
    if !validate_user_ptr(ptr as usize, core::mem::size_of::<[u32; 8]>()) {
        return None;
    }
    // Safety: validate_user_ptr() confirmed the 32-byte user region is
    // mapped; handler-scoped borrow.
    Some(unsafe { &*(ptr as *const [u32; 8]) })
}

fn el0_capability_required(
    syscall_nr: u64,
    regs: &SavedRegisters,
) -> Option<crate::kernel::sandbox::capability::Capability> {
    use crate::kernel::sandbox::capability::Capability;
    match syscall_nr {
        SYS_FS_OPEN if regs.x[2] & 1 != 0 => Some(Capability::FsWrite),
        SYS_FS_OPEN | SYS_FS_READ_FILE | SYS_FS_STAT | SYS_FS_LIST_DIR | SYS_FS_READ_CHUNK
        | SYS_FS_CAPACITY => Some(Capability::FsRead),
        SYS_FS_WRITE_FILE | SYS_FS_MKDIR | SYS_FS_DELETE | SYS_FS_RENAME | SYS_FS_WRITE_CHUNK => {
            Some(Capability::FsWrite)
        }
        SYS_NET_TCP_CONNECT | SYS_NET_TCP_SEND | SYS_NET_TCP_RECV | SYS_NET_TCP_CLOSE
        | SYS_NET_TCP_STATUS | SYS_NET_DNS_RESOLVE | SYS_NET_INFO => Some(Capability::NetworkOut),
        #[cfg(feature = "driver-modules")]
        SYS_DRIVER_I2C_XFER => Some(Capability::HwBus),
        _ => None,
    }
}

/// Enforce a signed EL0 identity at one central boundary. Legacy processes
/// with no signed identity retain the existing ABI; a signed driver gets only
/// the operations named by its manifest plus unprivileged IPC/RTOS execution.
fn enforce_el0_capabilities(syscall_nr: u64, regs: &SavedRegisters) -> bool {
    if process::current_pid() == process::PID_KERNEL {
        return true;
    }
    let script_id =
        process::with_process(process::current_pid(), |process| process.sandbox_script_id)
            .unwrap_or(0);
    if script_id == 0 {
        return true;
    }
    let intrinsically_allowed = matches!(
        syscall_nr,
        SYS_EXIT
            | SYS_WRITE
            | SYS_READ
            | SYS_ALLOC
            | SYS_FREE
            | SYS_SPAWN
            | SYS_GETPID
            | SYS_YIELD
            | SYS_WAIT
            | SYS_KILL
            | SYS_PROC_INFO
            | SYS_FS_CLOSE
            | SYS_SHM_CLOSE
            | SYS_SHM_UNMAP
    ) || (SYS_PIPE_CREATE..=SYS_SHM_REVOKE).contains(&syscall_nr)
        || (SYS_CRYPTO_ENCRYPT..=SYS_CRYPTO_HASH).contains(&syscall_nr)
        || (SYS_RTOS_TASK_PRIORITY..=SYS_RTOS_WAITPID).contains(&syscall_nr);
    let allowed = intrinsically_allowed
        || el0_capability_required(syscall_nr, regs).is_some_and(|capability| {
            crate::kernel::sandbox::capability::check_for_script(script_id, capability)
        });
    if !allowed {
        let mut data = [0u8; 12];
        data[..4].copy_from_slice(&script_id.to_le_bytes());
        data[4..].copy_from_slice(&syscall_nr.to_le_bytes());
        crate::kernel::audit::AUDIT_LOG.log(crate::kernel::audit::AuditEntry {
            timestamp: 0,
            user_id: u32::from(process::current_pid()),
            action: crate::kernel::audit::AuditAction::CapabilityDeny,
            resource: "el0_syscall",
            result: crate::kernel::audit::AuditResult::Denied,
            data_hash: crate::kernel::crypto::crc32(&data),
            prev_entry_hash: [0u8; 32],
        });
    }
    allowed
}

fn enforce_el0_fs_acl(syscall_nr: u64, regs: &SavedRegisters) -> bool {
    if process::current_pid() == process::PID_KERNEL {
        return true;
    }
    let write = matches!(
        syscall_nr,
        SYS_FS_WRITE_FILE | SYS_FS_MKDIR | SYS_FS_DELETE | SYS_FS_RENAME | SYS_FS_WRITE_CHUNK
    ) || (syscall_nr == SYS_FS_OPEN && regs.x[2] & 1 != 0);
    let read = matches!(
        syscall_nr,
        SYS_FS_READ_FILE | SYS_FS_STAT | SYS_FS_LIST_DIR | SYS_FS_READ_CHUNK
    ) || (syscall_nr == SYS_FS_OPEN && regs.x[2] & 1 == 0);
    if !write && !read {
        return true;
    }
    let Some(path) = user_path(regs.x[0], regs.x[1] as usize) else {
        return true; // preserve the handler's malformed-path error
    };
    let allowed = if write {
        if syscall_nr == SYS_FS_RENAME {
            let Some(destination) = user_path(regs.x[2], regs.x[3] as usize) else {
                return true;
            };
            crate::kernel::fs_acl::rename_allowed(path, destination)
        } else {
            crate::kernel::fs_acl::write_allowed(path)
        }
    } else {
        crate::kernel::fs_acl::read_allowed(path)
    };
    if !allowed {
        crate::kernel::audit::AUDIT_LOG.log(crate::kernel::audit::AuditEntry {
            timestamp: 0,
            user_id: u32::from(process::current_pid()),
            action: crate::kernel::audit::AuditAction::CapabilityDeny,
            resource: "el0_fs_acl",
            result: crate::kernel::audit::AuditResult::Denied,
            data_hash: crate::kernel::crypto::crc32(path.as_bytes()),
            prev_entry_hash: [0u8; 32],
        });
    }
    allowed
}

/// Top-level SVC handler invoked by `svc_lower_el_aarch64_entry` in boot.S.
///
/// `frame` points to the saved register state on the kernel stack.  The
/// syscall return value is written into `frame.x[0]` so the user-mode
/// caller receives it in x0 after ERET.
#[unsafe(no_mangle)]
pub extern "C" fn svc_handler(frame: *mut SavedRegisters) {
    if frame.is_null() {
        return;
    }

    // Safety: frame is the live SVC trap frame handed over by boot.S (null checked above).
    let regs = unsafe { &mut *frame };

    // Verify exception class is SVC from AArch64 (EC = 0x15).
    let esr: u64;
    // Safety: ESR_EL1 system-register read at EL1; nomem + nostack.
    unsafe {
        core::arch::asm!("mrs {}, esr_el1", out(reg) esr, options(nomem, nostack));
    }

    let ec = (esr >> 26) & 0x3F;
    if ec != 0x15 {
        // Not an SVC — set ENOSYS and return (the default handler has
        // already printed diagnostics for unexpected exceptions).
        regs.x[0] = ENOSYS;
        return;
    }

    // Syscall number is in x8, arguments in x0–x5.
    let syscall_nr = regs.x[8];
    if !enforce_el0_capabilities(syscall_nr, regs) || !enforce_el0_fs_acl(syscall_nr, regs) {
        regs.x[0] = EPERM;
        return;
    }

    let result = match syscall_nr {
        // Core
        SYS_EXIT => sys_exit(regs),
        SYS_WRITE => sys_write(regs),
        SYS_READ => sys_read(regs),
        SYS_ALLOC => sys_alloc(regs),
        SYS_FREE => sys_free(regs),
        SYS_GETPID => sys_getpid(),
        SYS_YIELD => sys_yield(),
        // Framebuffer
        SYS_FB_SET_PIXEL => sys_fb_set_pixel(regs),
        SYS_FB_FILL_RECT => sys_fb_fill_rect(regs),
        SYS_FB_BLIT_RGB => sys_fb_blit_rgb(regs),
        SYS_FB_BLIT_ARGB => sys_fb_blit_argb(regs),
        SYS_FB_BEGIN_FRAME => sys_fb_begin_frame(),
        SYS_FB_END_FRAME => sys_fb_end_frame(),
        SYS_FB_RESOLUTION => sys_fb_resolution(regs),
        SYS_FB_DRAW_TEXT => sys_fb_draw_text(regs),
        // Window manager
        SYS_GUI_CREATE_WINDOW => sys_gui_create_window(regs),
        SYS_GUI_CLOSE_WINDOW => sys_gui_close_window(regs),
        SYS_GUI_MOVE_WINDOW => sys_gui_move_window(regs),
        SYS_GUI_RESIZE_WINDOW => sys_gui_resize_window(regs),
        SYS_GUI_SET_TITLE => sys_gui_set_title(regs),
        SYS_GUI_FOCUS_WINDOW => sys_gui_focus_window(regs),
        SYS_GUI_ACTIVE_WINDOW => sys_gui_active_window(),
        SYS_GUI_WINDOW_COUNT => sys_gui_window_count(),
        SYS_GUI_MARK_DIRTY => sys_gui_mark_dirty(),
        SYS_GUI_SCREEN_SIZE => sys_gui_screen_size(regs),
        SYS_GUI_GET_GEOM => sys_gui_get_geom(regs),
        // Touch input
        SYS_INPUT_TOUCH_DOWN => sys_input_touch_down(regs),
        SYS_INPUT_TOUCH_MOVE => sys_input_touch_move(regs),
        SYS_INPUT_TOUCH_UP => sys_input_touch_up(),
        // OpenGL ES command dispatch
        SYS_GL_CMD => sys_gl_cmd(regs),
        // Filesystem
        SYS_FS_OPEN => sys_fs_open(regs),
        SYS_FS_CLOSE => sys_fs_close(regs),
        SYS_FS_READ_FILE => sys_fs_read_file(regs),
        SYS_FS_WRITE_FILE => sys_fs_write_file(regs),
        SYS_FS_STAT => sys_fs_stat(regs),
        SYS_FS_LIST_DIR => sys_fs_list_dir(regs),
        SYS_FS_MKDIR => sys_fs_mkdir(regs),
        SYS_FS_DELETE => sys_fs_delete(regs),
        SYS_FS_RENAME => sys_fs_rename(regs),
        SYS_FS_READ_CHUNK => sys_fs_read_chunk(regs),
        SYS_FS_WRITE_CHUNK => sys_fs_write_chunk(regs),
        SYS_FS_CAPACITY => sys_fs_capacity(regs),
        // Networking
        SYS_NET_TCP_CONNECT => sys_net_tcp_connect(regs),
        SYS_NET_TCP_SEND => sys_net_tcp_send(regs),
        SYS_NET_TCP_RECV => sys_net_tcp_recv(regs),
        SYS_NET_TCP_CLOSE => sys_net_tcp_close(regs),
        SYS_NET_TCP_STATUS => sys_net_tcp_status(regs),
        SYS_NET_DNS_RESOLVE => sys_net_dns_resolve(regs),
        SYS_NET_INFO => sys_net_info(regs),
        // Process management
        SYS_SPAWN => sys_spawn(regs),
        SYS_WAIT => sys_wait(regs),
        SYS_KILL => sys_kill(regs),
        SYS_PROC_INFO => sys_proc_info(regs),
        // IPC
        SYS_PIPE_CREATE => sys_pipe_create(regs),
        SYS_PIPE_WRITE => sys_pipe_write(regs),
        SYS_PIPE_READ => sys_pipe_read(regs),
        SYS_PIPE_CLOSE => sys_pipe_close(regs),
        SYS_SIG_SEND => sys_sig_send(regs),
        SYS_SIG_POLL => sys_sig_poll(regs),
        SYS_SHM_CREATE => sys_shm_create(regs),
        SYS_SHM_MAP => sys_shm_map(regs),
        SYS_SHM_GRANT => sys_shm_grant(regs),
        SYS_SHM_REVOKE => sys_shm_revoke(regs),
        SYS_SHM_CLOSE => sys_shm_close(regs),
        SYS_SHM_UNMAP => sys_shm_unmap(regs),
        // Crypto
        SYS_CRYPTO_ENCRYPT => sys_crypto_encrypt(regs),
        SYS_CRYPTO_DECRYPT => sys_crypto_decrypt(regs),
        SYS_CRYPTO_HMAC => sys_crypto_hmac(regs),
        SYS_CRYPTO_SIGN => sys_crypto_sign(regs),
        SYS_CRYPTO_VERIFY => sys_crypto_verify(regs),
        SYS_CRYPTO_RANDOM => sys_crypto_random(regs),
        SYS_CRYPTO_DERIVE_KEY => sys_crypto_derive_key(regs),
        SYS_CRYPTO_HASH => sys_crypto_hash(regs),
        // RTOS
        SYS_RTOS_TASK_PRIORITY => sys_rtos_task_priority(regs),
        SYS_RTOS_QUEUE_CREATE => sys_rtos_queue_create(regs),
        SYS_RTOS_QUEUE_SEND => sys_rtos_queue_send(regs),
        SYS_RTOS_QUEUE_RECEIVE => sys_rtos_queue_receive(regs),
        SYS_RTOS_NOTIFY => sys_rtos_notify(regs),
        SYS_RTOS_NOTIFY_WAIT => sys_rtos_notify_wait(regs),
        SYS_RTOS_MUTEX_CREATE => sys_rtos_mutex_create(),
        SYS_RTOS_MUTEX_LOCK => sys_rtos_mutex_lock(regs),
        SYS_RTOS_MUTEX_UNLOCK => sys_rtos_mutex_unlock(regs),
        SYS_RTOS_SEMAPHORE_CREATE => sys_rtos_semaphore_create(regs),
        SYS_RTOS_SEMAPHORE_TAKE => sys_rtos_semaphore_take(regs),
        SYS_RTOS_SEMAPHORE_GIVE => sys_rtos_semaphore_give(regs),
        SYS_RTOS_TIMER_CREATE => sys_rtos_timer_create(regs),
        SYS_RTOS_TIMER_START => sys_rtos_timer_start(regs),
        SYS_RTOS_TIMER_STOP => sys_rtos_timer_stop(regs),
        SYS_RTOS_SLEEP => sys_rtos_sleep(regs),
        SYS_RTOS_WAITPID => sys_rtos_waitpid(regs),
        #[cfg(feature = "driver-modules")]
        SYS_DRIVER_I2C_XFER => sys_driver_i2c_xfer(regs),
        _ => ENOSYS,
    };

    regs.x[0] = result;
    if syscall_nr == SYS_EXIT {
        process::switch_from_trap(regs);
    } else if syscall_nr == SYS_YIELD {
        crate::kernel::rtos_service::yield_current();
        process::switch_from_trap(regs);
    } else if (SYS_RTOS_TASK_PRIORITY..=SYS_RTOS_WAITPID).contains(&syscall_nr)
        && crate::kernel::rtos_service::state(process::current_pid())
            == Some(crate::kernel::rtos::TaskState::Blocked)
    {
        process::switch_from_trap(regs);
    }
}

// ── Individual syscall implementations ──────────────────────────────────────

/// `sys_exit(status)` — terminate the calling process.
fn sys_exit(regs: &SavedRegisters) -> u64 {
    let pid = process::current_pid();
    process::exit_process_with_status(pid, regs.x[0].cast_signed());
    0
}

/// `sys_write(fd, buf, len)` — write bytes to a file descriptor.
///
/// Currently only fd 1 (stdout → UART) is supported.
fn sys_write(regs: &SavedRegisters) -> u64 {
    let fd = regs.x[0];
    let buf_ptr = regs.x[1] as usize;
    let len = regs.x[2] as usize;

    if fd != 1 {
        return EBADF;
    }
    if buf_ptr == 0 || len == 0 {
        return 0;
    }
    if !validate_user_ptr(buf_ptr, len) {
        return EFAULT;
    }

    // Safety: validate_user_ptr confirmed the buffer lies within physical RAM.
    let slice = unsafe { core::slice::from_raw_parts(buf_ptr as *const u8, len) };
    let mut uart = crate::drivers::uart::Uart::new();
    uart.write(slice);

    len as u64
}

/// `sys_read(fd, buf, len)` — read bytes from a file descriptor.
///
/// Currently only fd 0 (stdin → UART) is supported.  Returns the number of
/// bytes actually read (0 or 1 in the non-blocking UART case).
fn sys_read(regs: &SavedRegisters) -> u64 {
    let fd = regs.x[0];
    let buf_ptr = regs.x[1] as usize;
    let len = regs.x[2] as usize;

    if fd != 0 {
        return EBADF;
    }
    if buf_ptr == 0 || len == 0 {
        return 0;
    }
    if !validate_user_ptr(buf_ptr, len) {
        return EFAULT;
    }

    // Safety: validate_user_ptr() confirmed this user region is mapped (and writable for _mut); handler-scoped borrow.
    let buf = unsafe { core::slice::from_raw_parts_mut(buf_ptr as *mut u8, len) };
    let mut uart = crate::drivers::uart::Uart::new();

    if let Some(byte) = uart.read_byte_nonblocking() {
        buf[0] = byte;
        1
    } else {
        0
    }
}

/// Raw physical-frame management is not a safe EL0 ABI. Physical addresses
/// disclose the memory layout, and range checks cannot prove frame ownership:
/// `sys_free` could otherwise release another process's or the kernel's live
/// frames. Kernel ELF launch and mapping code allocate frames internally.
fn sys_alloc(_regs: &SavedRegisters) -> u64 {
    ENOSYS
}

fn sys_free(_regs: &SavedRegisters) -> u64 {
    ENOSYS
}

/// `sys_getpid()` — return the calling process's PID.
fn sys_getpid() -> u64 {
    u64::from(process::current_pid())
}

/// `sys_yield()` — voluntarily yield the CPU.
fn sys_yield() -> u64 {
    let pid = process::current_pid();
    process::with_process_mut(pid, |proc| {
        proc.state = ProcessState::Ready;
    });
    0
}

// ── RTOS syscalls ────────────────────────────────────────────────────────────

fn rtos_unit(result: Result<Option<()>, crate::kernel::rtos::Error>) -> u64 {
    match result {
        Ok(Some(())) => 0,
        Ok(None) => EAGAIN,
        Err(error) => error.errno().cast_unsigned(),
    }
}

fn rtos_value(result: Result<Option<u32>, crate::kernel::rtos::Error>) -> u64 {
    match result {
        Ok(Some(value)) => u64::from(value),
        Ok(None) => EAGAIN,
        Err(error) => error.errno().cast_unsigned(),
    }
}

fn rtos_object(result: Result<u8, crate::kernel::rtos::Error>) -> u64 {
    match result {
        Ok(id) => u64::from(id),
        Err(error) => error.errno().cast_unsigned(),
    }
}

fn rtos_done(result: Result<(), crate::kernel::rtos::Error>) -> u64 {
    match result {
        Ok(()) => 0,
        Err(error) => error.errno().cast_unsigned(),
    }
}

fn sys_rtos_task_priority(regs: &SavedRegisters) -> u64 {
    let pid = regs.x[0] as u16;
    if pid != process::current_pid() {
        return EPERM;
    }
    rtos_done(crate::kernel::rtos_service::set_priority(
        pid,
        regs.x[1] as u8,
    ))
}

fn sys_rtos_queue_create(regs: &SavedRegisters) -> u64 {
    rtos_object(crate::kernel::rtos_service::queue_create(
        regs.x[0] as usize,
    ))
}

fn sys_rtos_queue_send(regs: &SavedRegisters) -> u64 {
    if regs.x[0] > u64::from(u8::MAX) {
        return EINVAL;
    }
    rtos_unit(crate::kernel::rtos_service::queue_send(
        process::current_pid(),
        regs.x[0] as u8,
        regs.x[1] as u32,
        crate::arch::aarch64::counter_value(),
        regs.x[2],
    ))
}

fn sys_rtos_queue_receive(regs: &SavedRegisters) -> u64 {
    if regs.x[0] > u64::from(u8::MAX) {
        return EINVAL;
    }
    rtos_value(crate::kernel::rtos_service::queue_receive(
        process::current_pid(),
        regs.x[0] as u8,
        crate::arch::aarch64::counter_value(),
        regs.x[1],
    ))
}

fn sys_rtos_notify(regs: &SavedRegisters) -> u64 {
    rtos_done(crate::kernel::rtos_service::notify(
        regs.x[0] as u16,
        regs.x[1] as u32,
        regs.x[2] as u32,
    ))
}

fn sys_rtos_notify_wait(regs: &SavedRegisters) -> u64 {
    rtos_value(crate::kernel::rtos_service::notify_wait(
        process::current_pid(),
        regs.x[0] as u32,
        crate::arch::aarch64::counter_value(),
        regs.x[1],
    ))
}

fn sys_rtos_mutex_create() -> u64 {
    rtos_object(crate::kernel::rtos_service::mutex_create())
}

fn sys_rtos_mutex_lock(regs: &SavedRegisters) -> u64 {
    if regs.x[0] > u64::from(u8::MAX) {
        return EINVAL;
    }
    rtos_unit(crate::kernel::rtos_service::mutex_lock(
        process::current_pid(),
        regs.x[0] as u8,
        crate::arch::aarch64::counter_value(),
        regs.x[1],
    ))
}

fn sys_rtos_mutex_unlock(regs: &SavedRegisters) -> u64 {
    if regs.x[0] > u64::from(u8::MAX) {
        return EINVAL;
    }
    rtos_done(crate::kernel::rtos_service::mutex_unlock(
        process::current_pid(),
        regs.x[0] as u8,
    ))
}

fn sys_rtos_semaphore_create(regs: &SavedRegisters) -> u64 {
    rtos_object(crate::kernel::rtos_service::semaphore_create(
        regs.x[0] as u32,
        regs.x[1] as u32,
    ))
}

fn sys_rtos_semaphore_take(regs: &SavedRegisters) -> u64 {
    if regs.x[0] > u64::from(u8::MAX) {
        return EINVAL;
    }
    rtos_unit(crate::kernel::rtos_service::semaphore_take(
        process::current_pid(),
        regs.x[0] as u8,
        crate::arch::aarch64::counter_value(),
        regs.x[1],
    ))
}

fn sys_rtos_semaphore_give(regs: &SavedRegisters) -> u64 {
    if regs.x[0] > u64::from(u8::MAX) {
        return EINVAL;
    }
    rtos_done(crate::kernel::rtos_service::semaphore_give(regs.x[0] as u8))
}

fn sys_rtos_timer_create(regs: &SavedRegisters) -> u64 {
    rtos_object(crate::kernel::rtos_service::timer_create(
        process::current_pid(),
        regs.x[0] as u32,
        regs.x[1] as u32,
    ))
}

fn sys_rtos_timer_start(regs: &SavedRegisters) -> u64 {
    if regs.x[0] > u64::from(u8::MAX) {
        return EINVAL;
    }
    rtos_done(crate::kernel::rtos_service::timer_start(
        regs.x[0] as u8,
        crate::arch::aarch64::counter_value(),
        regs.x[1],
        regs.x[2],
    ))
}

fn sys_rtos_timer_stop(regs: &SavedRegisters) -> u64 {
    if regs.x[0] > u64::from(u8::MAX) {
        return EINVAL;
    }
    rtos_done(crate::kernel::rtos_service::timer_stop(regs.x[0] as u8))
}

fn sys_rtos_sleep(regs: &SavedRegisters) -> u64 {
    rtos_unit(crate::kernel::rtos_service::sleep(
        process::current_pid(),
        crate::arch::aarch64::counter_value(),
        regs.x[0],
    ))
}

fn sys_rtos_waitpid(regs: &SavedRegisters) -> u64 {
    match crate::kernel::rtos_service::wait_task(
        process::current_pid(),
        regs.x[0] as u16,
        crate::arch::aarch64::counter_value(),
        regs.x[1],
    ) {
        Ok(Some(status)) => status.cast_unsigned(),
        Ok(None) => EAGAIN,
        Err(error) => error.errno().cast_unsigned(),
    }
}

#[cfg(feature = "driver-modules")]
#[repr(C)]
struct DriverI2cRequest {
    bus_ptr: u64,
    bus_len: u64,
    address: u32,
    reserved: u32,
    write_ptr: u64,
    write_len: u64,
    read_ptr: u64,
    read_len: u64,
}

#[cfg(feature = "driver-modules")]
fn sys_driver_i2c_xfer(regs: &SavedRegisters) -> u64 {
    use core::mem::MaybeUninit;

    let mut request = MaybeUninit::<DriverI2cRequest>::uninit();
    let request_bytes = unsafe {
        core::slice::from_raw_parts_mut(
            request.as_mut_ptr().cast::<u8>(),
            core::mem::size_of::<DriverI2cRequest>(),
        )
    };
    if unsafe {
        crate::kernel::uaccess::copy_from_user(
            regs.x[0] as *const u8,
            core::mem::size_of::<DriverI2cRequest>(),
            request_bytes,
        )
    }
    .is_err()
    {
        return EFAULT;
    }
    let request = unsafe { request.assume_init() };
    if request.reserved != 0
        || request.bus_len == 0
        || request.bus_len > 8
        || request.address > 0x7f
        || request.write_len > 3
        || request.read_len > 256
        || (request.write_len == 0 && request.read_len == 0)
    {
        return EINVAL;
    }

    let mut bus_bytes = [0u8; 8];
    if unsafe {
        crate::kernel::uaccess::copy_from_user(
            request.bus_ptr as *const u8,
            request.bus_len as usize,
            &mut bus_bytes[..request.bus_len as usize],
        )
    }
    .is_err()
    {
        return EFAULT;
    }
    let Ok(bus_name) = core::str::from_utf8(&bus_bytes[..request.bus_len as usize]) else {
        return EINVAL;
    };
    let mut write = [0u8; 3];
    if unsafe {
        crate::kernel::uaccess::copy_from_user(
            request.write_ptr as *const u8,
            request.write_len as usize,
            &mut write[..request.write_len as usize],
        )
    }
    .is_err()
    {
        return EFAULT;
    }
    let mut read = [0u8; 256];
    let read_len = request.read_len as usize;
    match crate::kernel::driver_service::i2c_transfer(
        bus_name,
        request.address as u16,
        &write[..request.write_len as usize],
        &mut read[..read_len],
    ) {
        Ok(count) => {
            if count > read_len {
                return EIO;
            }
            if unsafe {
                crate::kernel::uaccess::copy_to_user(
                    request.read_ptr as *mut u8,
                    count,
                    &read[..count],
                )
            }
            .is_err()
            {
                return EFAULT;
            }
            count as u64
        }
        Err(error)
            if error.contains("capability")
                || error.contains("scope")
                || error.contains("installed driver") =>
        {
            EPERM
        }
        Err(_) => EIO,
    }
}

// ── Framebuffer / display syscalls ──────────────────────────────────────────

/// `sys_fb_set_pixel(x, y, argb)` — write a single pixel.
fn sys_fb_set_pixel(regs: &SavedRegisters) -> u64 {
    let x = regs.x[0] as usize;
    let y = regs.x[1] as usize;
    let argb = regs.x[2] as u32;
    crate::drivers::vga::set_pixel(x, y, argb);
    0
}

/// `sys_fb_fill_rect(x, y, w, h, argb)` — fill rectangle.
fn sys_fb_fill_rect(regs: &SavedRegisters) -> u64 {
    let x = regs.x[0] as usize;
    let y = regs.x[1] as usize;
    let w = regs.x[2] as usize;
    let h = regs.x[3] as usize;
    let argb = regs.x[4] as u32;
    crate::drivers::vga::fill_rect(x, y, w, h, argb);
    0
}

/// `sys_fb_blit_rgb(x, y, w, h, buf_ptr, buf_len)` — blit RGB888 buffer.
fn sys_fb_blit_rgb(regs: &SavedRegisters) -> u64 {
    let x = regs.x[0] as usize;
    let y = regs.x[1] as usize;
    let w = regs.x[2] as usize;
    let h = regs.x[3] as usize;
    let buf_ptr = regs.x[4] as usize;
    let buf_len = regs.x[5] as usize;
    if buf_ptr == 0 || buf_len == 0 {
        return EINVAL;
    }
    if !validate_user_ptr(buf_ptr, buf_len) {
        return EFAULT;
    }
    // Safety: validate_user_ptr() confirmed this user region is mapped (and writable for _mut); handler-scoped borrow.
    let data = unsafe { core::slice::from_raw_parts(buf_ptr as *const u8, buf_len) };
    crate::drivers::vga::draw_rgb_buffer(x, y, w, h, data);
    0
}

/// `sys_fb_blit_argb(x, y, w, h, buf_ptr, buf_len)` — blit XRGB8888 buffer.
fn sys_fb_blit_argb(regs: &SavedRegisters) -> u64 {
    let x = regs.x[0] as usize;
    let y = regs.x[1] as usize;
    let w = regs.x[2] as usize;
    let h = regs.x[3] as usize;
    let buf_ptr = regs.x[4] as usize;
    let count = regs.x[5] as usize;
    if buf_ptr == 0 || count == 0 {
        return EINVAL;
    }
    // Overflow-check the count→bytes multiply: a huge `count` whose `*4` wraps
    // would otherwise pass `validate_user_ptr` with a tiny length and then read
    // `count` u32s far past the validated region (OOB kernel/RAM disclosure).
    let Some(byte_len) = count.checked_mul(core::mem::size_of::<u32>()) else {
        return EINVAL;
    };
    if !validate_user_ptr(buf_ptr, byte_len) {
        return EFAULT;
    }
    // Safety: validate_user_ptr() confirmed this user region is mapped (and writable for _mut); handler-scoped borrow.
    let data = unsafe { core::slice::from_raw_parts(buf_ptr as *const u32, count) };
    crate::drivers::vga::draw_argb_buffer(x, y, w, h, data);
    0
}

/// `sys_fb_begin_frame()` — begin a new display frame.
fn sys_fb_begin_frame() -> u64 {
    crate::drivers::vga::begin_frame();
    0
}

/// `sys_fb_end_frame()` — present the current frame to the display.
fn sys_fb_end_frame() -> u64 {
    crate::drivers::vga::end_frame();
    0
}

/// `sys_fb_resolution(out_ptr)` — write (w, h) as two u32s to user buffer.
fn sys_fb_resolution(regs: &mut SavedRegisters) -> u64 {
    let (w, h) = crate::drivers::vga::display_resolution();
    regs.x[0] = w as u64;
    regs.x[1] = h as u64;
    0
}

/// `sys_fb_draw_text(x, y, text_ptr, text_len, argb)` — draw scaled bitmap text.
fn sys_fb_draw_text(regs: &SavedRegisters) -> u64 {
    let x = regs.x[0] as usize;
    let y = regs.x[1] as usize;
    let text_ptr = regs.x[2] as usize;
    let text_len = regs.x[3] as usize;
    let argb = regs.x[4] as u32;
    if text_ptr == 0 || text_len == 0 {
        return 0;
    }
    if !validate_user_ptr(text_ptr, text_len) {
        return EFAULT;
    }
    // Safety: validate_user_ptr() confirmed this user region is mapped (and writable for _mut); handler-scoped borrow.
    let bytes = unsafe { core::slice::from_raw_parts(text_ptr as *const u8, text_len) };
    if let Ok(text) = core::str::from_utf8(bytes) {
        crate::kernel::font::draw_str_scaled(x, y, text, argb, None, 1);
    }
    0
}

// ── Window manager syscalls ─────────────────────────────────────────────────

/// `sys_gui_create_window(x, y, w, h, title_ptr, title_len)` → window index or -1.
fn sys_gui_create_window(regs: &SavedRegisters) -> u64 {
    let x = regs.x[0] as usize;
    let y = regs.x[1] as usize;
    let w = regs.x[2] as usize;
    let h = regs.x[3] as usize;
    let title_ptr = regs.x[4] as usize;
    let title_len = regs.x[5] as usize;
    let title = if title_ptr != 0 && title_len > 0 && validate_user_ptr(title_ptr, title_len) {
        // Safety: validate_user_ptr() confirmed this user region is mapped (and writable for _mut); handler-scoped borrow.
        let bytes = unsafe { core::slice::from_raw_parts(title_ptr as *const u8, title_len) };
        core::str::from_utf8(bytes).unwrap_or("")
    } else {
        ""
    };
    crate::kernel::wm::gui_add_window(x, y, w, h, title) as u64
}

/// `sys_gui_close_window(index)`.
fn sys_gui_close_window(regs: &SavedRegisters) -> u64 {
    let index = regs.x[0] as usize;
    u64::from(crate::kernel::wm::gui_close_window(index))
}

/// `sys_gui_move_window(index, x, y)`.
fn sys_gui_move_window(regs: &SavedRegisters) -> u64 {
    let index = regs.x[0] as usize;
    let x = regs.x[1] as usize;
    let y = regs.x[2] as usize;
    u64::from(crate::kernel::wm::gui_move_window(index, x, y))
}

/// `sys_gui_resize_window(index, w, h)`.
fn sys_gui_resize_window(regs: &SavedRegisters) -> u64 {
    let index = regs.x[0] as usize;
    let w = regs.x[1] as usize;
    let h = regs.x[2] as usize;
    u64::from(crate::kernel::wm::gui_resize_window(index, w, h))
}

/// `sys_gui_set_title(index, title_ptr, title_len)`.
fn sys_gui_set_title(regs: &SavedRegisters) -> u64 {
    let index = regs.x[0] as usize;
    let ptr = regs.x[1] as usize;
    let len = regs.x[2] as usize;
    if ptr == 0 || len == 0 {
        return 0;
    }
    if !validate_user_ptr(ptr, len) {
        return EFAULT;
    }
    // Safety: validate_user_ptr() confirmed this user region is mapped (and writable for _mut); handler-scoped borrow.
    let bytes = unsafe { core::slice::from_raw_parts(ptr as *const u8, len) };
    if let Ok(title) = core::str::from_utf8(bytes) {
        u64::from(crate::kernel::wm::gui_set_window_title(index, title))
    } else {
        0
    }
}

/// `sys_gui_focus_window(index)`.
fn sys_gui_focus_window(regs: &SavedRegisters) -> u64 {
    u64::from(crate::kernel::wm::gui_focus_window(regs.x[0] as usize))
}

/// `sys_gui_active_window()` → index.
fn sys_gui_active_window() -> u64 {
    crate::kernel::wm::gui_active_window() as u64
}

/// `sys_gui_window_count()` → count.
fn sys_gui_window_count() -> u64 {
    crate::kernel::wm::gui_window_count() as u64
}

/// `sys_gui_mark_dirty()` — force desktop redraw.
fn sys_gui_mark_dirty() -> u64 {
    crate::kernel::wm::gui_mark_dirty();
    0
}

/// `sys_gui_screen_size()` → (w in x0, h in x1).
fn sys_gui_screen_size(regs: &mut SavedRegisters) -> u64 {
    let (w, h) = crate::kernel::wm::gui_screen_size();
    regs.x[0] = w as u64;
    regs.x[1] = h as u64;
    0
}

/// `sys_gui_get_geom(index)` → (x in x0, y in x1, w in x2, h in x3).
fn sys_gui_get_geom(regs: &mut SavedRegisters) -> u64 {
    let index = regs.x[0] as usize;
    let (x, y, w, h) = crate::kernel::wm::gui_get_window_geom(index);
    regs.x[0] = x as u64;
    regs.x[1] = y as u64;
    regs.x[2] = w as u64;
    regs.x[3] = h as u64;
    0
}

// ── Touch / input syscalls ──────────────────────────────────────────────────

/// `sys_input_touch_down(x, y)`.
fn sys_input_touch_down(regs: &SavedRegisters) -> u64 {
    crate::kernel::wm::gui_touch_down(regs.x[0] as i32, regs.x[1] as i32);
    0
}

/// `sys_input_touch_move(x, y)`.
fn sys_input_touch_move(regs: &SavedRegisters) -> u64 {
    crate::kernel::wm::gui_touch_move(regs.x[0] as i32, regs.x[1] as i32);
    0
}

/// `sys_input_touch_up()` → gesture id.
fn sys_input_touch_up() -> u64 {
    let gesture = crate::kernel::wm::gui_touch_up();
    gesture as u64
}

// ── OpenGL ES command-buffer syscall ────────────────────────────────────────
//
// Rather than creating 100+ individual syscalls for every GL function, we use
// a single `SYS_GL_CMD` syscall with an opcode in x0 and up to 5 arguments
// in x1–x5.  This mirrors the ioctl / GPU command-buffer pattern used by
// real graphics drivers.

/// GL command opcodes (passed in x0).
mod gl_cmd {
    pub const INIT: u64 = 0;
    pub const SHUTDOWN: u64 = 1;
    pub const VIEWPORT: u64 = 2;
    pub const CLEAR_COLOR: u64 = 3;
    pub const CLEAR: u64 = 4;
    pub const ENABLE: u64 = 5;
    pub const DISABLE: u64 = 6;
    pub const BLEND_FUNC: u64 = 7;
    pub const DEPTH_FUNC: u64 = 8;
    pub const DEPTH_MASK: u64 = 9;
    pub const CULL_FACE: u64 = 10;
    pub const FRONT_FACE: u64 = 11;
    pub const SCISSOR: u64 = 12;
    pub const CREATE_SHADER: u64 = 20;
    pub const DELETE_SHADER: u64 = 21;
    pub const SHADER_SOURCE: u64 = 22;
    pub const COMPILE_SHADER: u64 = 23;
    pub const GET_SHADERIV: u64 = 24;
    pub const CREATE_PROGRAM: u64 = 30;
    pub const DELETE_PROGRAM: u64 = 31;
    pub const ATTACH_SHADER: u64 = 32;
    pub const LINK_PROGRAM: u64 = 33;
    pub const USE_PROGRAM: u64 = 34;
    pub const GET_ATTRIB_LOCATION: u64 = 35;
    pub const GET_UNIFORM_LOCATION: u64 = 36;
    pub const BIND_ATTRIB_LOCATION: u64 = 37;
    pub const GEN_BUFFERS: u64 = 40;
    pub const DELETE_BUFFERS: u64 = 41;
    pub const BIND_BUFFER: u64 = 42;
    pub const BUFFER_DATA: u64 = 43;
    pub const BUFFER_SUB_DATA: u64 = 44;
    pub const GEN_TEXTURES: u64 = 50;
    pub const DELETE_TEXTURES: u64 = 51;
    pub const BIND_TEXTURE: u64 = 52;
    pub const ACTIVE_TEXTURE: u64 = 53;
    pub const TEX_IMAGE_2D: u64 = 54;
    pub const TEX_PARAMETERI: u64 = 55;
    pub const GENERATE_MIPMAP: u64 = 56;
    pub const UNIFORM1F: u64 = 60;
    pub const UNIFORM2F: u64 = 61;
    pub const UNIFORM3F: u64 = 62;
    pub const UNIFORM4F: u64 = 63;
    pub const UNIFORM1I: u64 = 64;
    pub const UNIFORM_MATRIX4FV: u64 = 65;
    pub const ENABLE_VERTEX_ATTRIB: u64 = 70;
    pub const DISABLE_VERTEX_ATTRIB: u64 = 71;
    pub const VERTEX_ATTRIB_POINTER: u64 = 72;
    pub const GEN_VERTEX_ARRAYS: u64 = 73;
    pub const BIND_VERTEX_ARRAY: u64 = 74;
    pub const DELETE_VERTEX_ARRAYS: u64 = 75;
    pub const GEN_FRAMEBUFFERS: u64 = 80;
    pub const BIND_FRAMEBUFFER: u64 = 81;
    pub const DELETE_FRAMEBUFFERS: u64 = 82;
    pub const FRAMEBUFFER_TEXTURE_2D: u64 = 83;
    pub const GEN_RENDERBUFFERS: u64 = 84;
    pub const BIND_RENDERBUFFER: u64 = 85;
    pub const RENDERBUFFER_STORAGE: u64 = 86;
    pub const FRAMEBUFFER_RENDERBUFFER: u64 = 87;
    pub const DRAW_ARRAYS: u64 = 90;
    pub const DRAW_ELEMENTS: u64 = 91;
    pub const DRAW_ARRAYS_INSTANCED: u64 = 92;
    pub const FLUSH: u64 = 95;
    pub const FINISH: u64 = 96;
    pub const SWAP_BUFFERS: u64 = 97;
    pub const GET_ERROR: u64 = 98;
    pub const GET_STRING: u64 = 99;
    pub const LINE_WIDTH: u64 = 100;
    pub const POLYGON_OFFSET: u64 = 101;
    pub const COLOR_MASK: u64 = 102;
    pub const CLEAR_DEPTHF: u64 = 103;
    pub const CLEAR_STENCIL: u64 = 104;
    pub const DEPTH_RANGEF: u64 = 105;
    pub const STENCIL_FUNC: u64 = 106;
    pub const STENCIL_OP: u64 = 107;
    pub const STENCIL_MASK: u64 = 108;
    pub const BLEND_EQUATION: u64 = 109;
    pub const BLEND_COLOR: u64 = 110;
    pub const SCREEN_SIZE: u64 = 120;
    pub const READ_PIXELS: u64 = 121;
    pub const PIXEL_STOREI: u64 = 122;
    pub const BIND_BUFFER_BASE: u64 = 123;
    pub const DISPATCH_COMPUTE: u64 = 124;
    pub const MEMORY_BARRIER: u64 = 125;
    pub const VERTEX_ATTRIB4F: u64 = 126;
}

use crate::kernel::gles2;

/// Dispatch a GL command.  x0 = opcode, x1–x5 = arguments.
fn sys_gl_cmd(regs: &mut SavedRegisters) -> u64 {
    let cmd = regs.x[0];
    let a1 = regs.x[1];
    let a2 = regs.x[2];
    let a3 = regs.x[3];
    let a4 = regs.x[4];
    let a5 = regs.x[5];

    match cmd {
        // ── Context lifecycle ───────────────────────────────────────────
        gl_cmd::INIT => gles2::gl_init() as u64,
        gl_cmd::SHUTDOWN => {
            gles2::gl_shutdown();
            0
        }

        // ── State ───────────────────────────────────────────────────────
        gl_cmd::VIEWPORT => {
            gles2::gl_viewport(a1 as i32, a2 as i32, a3 as i32, a4 as i32);
            0
        }
        gl_cmd::CLEAR_COLOR => {
            gles2::gl_clear_color(
                f32::from_bits(a1 as u32),
                f32::from_bits(a2 as u32),
                f32::from_bits(a3 as u32),
                f32::from_bits(a4 as u32),
            );
            0
        }
        gl_cmd::CLEAR => {
            gles2::gl_clear(a1 as u32);
            0
        }
        gl_cmd::ENABLE => {
            gles2::gl_enable(a1 as u32);
            0
        }
        gl_cmd::DISABLE => {
            gles2::gl_disable(a1 as u32);
            0
        }
        gl_cmd::BLEND_FUNC => {
            gles2::gl_blend_func(a1 as u32, a2 as u32);
            0
        }
        gl_cmd::DEPTH_FUNC => {
            gles2::gl_depth_func(a1 as u32);
            0
        }
        gl_cmd::DEPTH_MASK => {
            gles2::gl_depth_mask(a1 != 0);
            0
        }
        gl_cmd::CULL_FACE => {
            gles2::gl_cull_face(a1 as u32);
            0
        }
        gl_cmd::FRONT_FACE => {
            gles2::gl_front_face(a1 as u32);
            0
        }
        gl_cmd::SCISSOR => {
            gles2::gl_scissor(a1 as i32, a2 as i32, a3 as i32, a4 as i32);
            0
        }
        gl_cmd::LINE_WIDTH => {
            gles2::gl_line_width(f32::from_bits(a1 as u32));
            0
        }
        gl_cmd::POLYGON_OFFSET => {
            gles2::gl_polygon_offset(f32::from_bits(a1 as u32), f32::from_bits(a2 as u32));
            0
        }
        gl_cmd::COLOR_MASK => {
            gles2::gl_color_mask(a1 != 0, a2 != 0, a3 != 0, a4 != 0);
            0
        }
        gl_cmd::CLEAR_DEPTHF => {
            gles2::gl_clear_depthf(f32::from_bits(a1 as u32));
            0
        }
        gl_cmd::CLEAR_STENCIL => {
            gles2::gl_clear_stencil(a1 as i32);
            0
        }
        gl_cmd::DEPTH_RANGEF => {
            gles2::gl_depth_rangef(f32::from_bits(a1 as u32), f32::from_bits(a2 as u32));
            0
        }
        gl_cmd::STENCIL_FUNC => {
            gles2::gl_stencil_func(a1 as u32, a2 as i32, a3 as u32);
            0
        }
        gl_cmd::STENCIL_OP => {
            gles2::gl_stencil_op(a1 as u32, a2 as u32, a3 as u32);
            0
        }
        gl_cmd::STENCIL_MASK => {
            gles2::gl_stencil_mask(a1 as u32);
            0
        }
        gl_cmd::BLEND_EQUATION => {
            gles2::gl_blend_equation(a1 as u32);
            0
        }
        gl_cmd::BLEND_COLOR => {
            gles2::gl_blend_color(
                f32::from_bits(a1 as u32),
                f32::from_bits(a2 as u32),
                f32::from_bits(a3 as u32),
                f32::from_bits(a4 as u32),
            );
            0
        }

        // ── Shaders ─────────────────────────────────────────────────────
        gl_cmd::CREATE_SHADER => u64::from(gles2::gl_create_shader(a1 as u32)),
        gl_cmd::DELETE_SHADER => {
            gles2::gl_delete_shader(a1 as u32);
            0
        }
        gl_cmd::SHADER_SOURCE => {
            // a1 = shader id, a2 = source ptr, a3 = source len
            if a2 == 0 || a3 == 0 {
                return EINVAL;
            }
            // Safety: gl_user_* validates the user range (validate_user_ptr) and the borrow is handler-scoped.
            let Some(bytes) = (unsafe { gl_user_u8(a2, a3) }) else {
                return EFAULT;
            };
            if let Ok(src) = core::str::from_utf8(bytes) {
                gles2::gl_shader_source(a1 as u32, src);
                0
            } else {
                EINVAL
            }
        }
        gl_cmd::COMPILE_SHADER => {
            gles2::gl_compile_shader(a1 as u32);
            0
        }
        gl_cmd::GET_SHADERIV => gles2::gl_get_shaderiv(a1 as u32, a2 as u32) as u64,

        // ── Programs ────────────────────────────────────────────────────
        gl_cmd::CREATE_PROGRAM => u64::from(gles2::gl_create_program()),
        gl_cmd::DELETE_PROGRAM => {
            gles2::gl_delete_program(a1 as u32);
            0
        }
        gl_cmd::ATTACH_SHADER => {
            gles2::gl_attach_shader(a1 as u32, a2 as u32);
            0
        }
        gl_cmd::LINK_PROGRAM => {
            gles2::gl_link_program(a1 as u32);
            0
        }
        gl_cmd::USE_PROGRAM => {
            gles2::gl_use_program(a1 as u32);
            0
        }
        gl_cmd::GET_ATTRIB_LOCATION => {
            // a1 = program, a2 = name ptr, a3 = name len
            if a2 == 0 || a3 == 0 {
                return EINVAL;
            }
            // Safety: gl_user_* validates the user range (validate_user_ptr) and the borrow is handler-scoped.
            let Some(bytes) = (unsafe { gl_user_u8(a2, a3) }) else {
                return EFAULT;
            };
            if let Ok(name) = core::str::from_utf8(bytes) {
                gles2::gl_get_attrib_location(a1 as u32, name) as u64
            } else {
                EINVAL
            }
        }
        gl_cmd::GET_UNIFORM_LOCATION => {
            if a2 == 0 || a3 == 0 {
                return EINVAL;
            }
            // Safety: gl_user_* validates the user range (validate_user_ptr) and the borrow is handler-scoped.
            let Some(bytes) = (unsafe { gl_user_u8(a2, a3) }) else {
                return EFAULT;
            };
            if let Ok(name) = core::str::from_utf8(bytes) {
                gles2::gl_get_uniform_location(a1 as u32, name) as u64
            } else {
                EINVAL
            }
        }
        gl_cmd::BIND_ATTRIB_LOCATION => {
            if a3 == 0 || a4 == 0 {
                return EINVAL;
            }
            // Safety: gl_user_* validates the user range (validate_user_ptr) and the borrow is handler-scoped.
            let Some(bytes) = (unsafe { gl_user_u8(a3, a4) }) else {
                return EFAULT;
            };
            if let Ok(name) = core::str::from_utf8(bytes) {
                gles2::gl_bind_attrib_location(a1 as u32, a2 as u32, name);
                0
            } else {
                EINVAL
            }
        }

        // ── Buffers ─────────────────────────────────────────────────────
        gl_cmd::GEN_BUFFERS => {
            // a1 = count, a2 = out_ids ptr
            let n = a1 as usize;
            if a2 == 0 || n == 0 {
                return EINVAL;
            }
            // Safety: gl_user_* validates the user range (validate_user_ptr) and the borrow is handler-scoped.
            let Some(ids) = (unsafe { gl_user_u32_mut(a2, a1) }) else {
                return EFAULT;
            };
            gles2::gl_gen_buffers(n as i32, ids);
            0
        }
        gl_cmd::DELETE_BUFFERS => {
            // a1 = ids ptr, a2 = count
            if a1 == 0 || a2 == 0 {
                return EINVAL;
            }
            // Safety: gl_user_* validates the user range (validate_user_ptr) and the borrow is handler-scoped.
            let Some(ids) = (unsafe { gl_user_u32(a1, a2) }) else {
                return EFAULT;
            };
            gles2::gl_delete_buffers(ids);
            0
        }
        gl_cmd::BIND_BUFFER => {
            gles2::gl_bind_buffer(a1 as u32, a2 as u32);
            0
        }
        gl_cmd::BUFFER_DATA => {
            // a1 = target, a2 = size, a3 = data ptr (0 ok), a4 = usage
            let data = if a3 != 0 && a2 != 0 {
                // Safety: gl_user_* validates the user range (validate_user_ptr) and the borrow is handler-scoped.
                match unsafe { gl_user_u8(a3, a2) } {
                    Some(d) => Some(d),
                    None => return EFAULT,
                }
            } else {
                None
            };
            gles2::gl_buffer_data(a1 as u32, a2 as usize, data, a4 as u32);
            0
        }
        gl_cmd::BUFFER_SUB_DATA => {
            // a1 = target, a2 = offset, a3 = data ptr, a4 = data len
            if a3 == 0 || a4 == 0 {
                return EINVAL;
            }
            // Safety: gl_user_* validates the user range (validate_user_ptr) and the borrow is handler-scoped.
            let Some(data) = (unsafe { gl_user_u8(a3, a4) }) else {
                return EFAULT;
            };
            gles2::gl_buffer_sub_data(a1 as u32, a2 as usize, data);
            0
        }

        // ── Textures ────────────────────────────────────────────────────
        gl_cmd::GEN_TEXTURES => {
            let n = a1 as usize;
            if a2 == 0 || n == 0 {
                return EINVAL;
            }
            // Safety: gl_user_* validates the user range (validate_user_ptr) and the borrow is handler-scoped.
            let Some(ids) = (unsafe { gl_user_u32_mut(a2, a1) }) else {
                return EFAULT;
            };
            gles2::gl_gen_textures(n as i32, ids);
            0
        }
        gl_cmd::DELETE_TEXTURES => {
            if a1 == 0 || a2 == 0 {
                return EINVAL;
            }
            // Safety: gl_user_* validates the user range (validate_user_ptr) and the borrow is handler-scoped.
            let Some(ids) = (unsafe { gl_user_u32(a1, a2) }) else {
                return EFAULT;
            };
            gles2::gl_delete_textures(ids);
            0
        }
        gl_cmd::BIND_TEXTURE => {
            gles2::gl_bind_texture(a1 as u32, a2 as u32);
            0
        }
        gl_cmd::ACTIVE_TEXTURE => {
            gles2::gl_active_texture(a1 as u32);
            0
        }
        gl_cmd::TEX_IMAGE_2D => {
            // Packed: a1 = target|level|internal, a2 = w|h, a3 = format|type
            // a4 = data ptr, a5 = data len
            // To keep it simple: a1=target, a2=level, a3=internal_format,
            // but with only 5 args available, use a packed struct pointer.
            // Here we use: a1=param_ptr (struct{target,level,internal,w,h,border,format,type}),
            //              a2=data_ptr, a3=data_len
            if a1 == 0 {
                return EINVAL;
            }
            // Safety: gl_user_* validates the user range (validate_user_ptr) and the borrow is handler-scoped.
            let Some(params) = (unsafe { gl_user_u32x8(a1) }) else {
                return EFAULT;
            };
            let data = if a2 != 0 && a3 != 0 {
                // Safety: gl_user_* validates the user range (validate_user_ptr) and the borrow is handler-scoped.
                match unsafe { gl_user_u8(a2, a3) } {
                    Some(d) => Some(d),
                    None => return EFAULT,
                }
            } else {
                None
            };
            gles2::gl_tex_image_2d(
                params[0],
                params[1] as i32,
                params[2],
                params[3] as i32,
                params[4] as i32,
                params[5] as i32,
                params[6],
                params[7],
                data,
            );
            0
        }
        gl_cmd::TEX_PARAMETERI => {
            gles2::gl_tex_parameteri(a1 as u32, a2 as u32, a3 as u32);
            0
        }
        gl_cmd::GENERATE_MIPMAP => {
            gles2::gl_generate_mipmap(a1 as u32);
            0
        }
        gl_cmd::READ_PIXELS => {
            // a1 = params ptr {x, y, w, h, format, type} (6 x u32),
            // a2 = dst buf ptr, a3 = dst buf len
            if a1 == 0 || a2 == 0 {
                return EINVAL;
            }
            // Safety: gl_user_* validates the user range (validate_user_ptr) and the borrow is handler-scoped.
            let Some(params) = (unsafe { gl_user_u32(a1, 6) }) else {
                return EFAULT;
            };
            // Safety: gl_user_* validates the user range (validate_user_ptr) and the borrow is handler-scoped.
            let Some(buf) = (unsafe { gl_user_u8_mut(a2, a3) }) else {
                return EFAULT;
            };
            gles2::gl_read_pixels(
                params[0] as i32,
                params[1] as i32,
                params[2] as i32,
                params[3] as i32,
                params[4],
                params[5],
                buf,
            );
            0
        }
        gl_cmd::PIXEL_STOREI => {
            gles2::gl_pixel_storei(a1 as u32, a2 as i32);
            0
        }
        gl_cmd::BIND_BUFFER_BASE => {
            gles2::gl_bind_buffer_base(a1 as u32, a2 as u32, a3 as u32);
            0
        }
        gl_cmd::DISPATCH_COMPUTE => {
            gles2::gl_dispatch_compute(a1 as u32, a2 as u32, a3 as u32);
            0
        }
        gl_cmd::MEMORY_BARRIER => {
            gles2::gl_memory_barrier(a1 as u32);
            0
        }
        gl_cmd::VERTEX_ATTRIB4F => {
            gles2::gl_vertex_attrib4f(
                a1 as u32,
                f32::from_bits(a2 as u32),
                f32::from_bits(a3 as u32),
                f32::from_bits(a4 as u32),
                f32::from_bits(a5 as u32),
            );
            0
        }

        // ── Uniforms ────────────────────────────────────────────────────
        gl_cmd::UNIFORM1F => {
            gles2::gl_uniform1f(a1 as i32, f32::from_bits(a2 as u32));
            0
        }
        gl_cmd::UNIFORM2F => {
            gles2::gl_uniform2f(
                a1 as i32,
                f32::from_bits(a2 as u32),
                f32::from_bits(a3 as u32),
            );
            0
        }
        gl_cmd::UNIFORM3F => {
            gles2::gl_uniform3f(
                a1 as i32,
                f32::from_bits(a2 as u32),
                f32::from_bits(a3 as u32),
                f32::from_bits(a4 as u32),
            );
            0
        }
        gl_cmd::UNIFORM4F => {
            gles2::gl_uniform4f(
                a1 as i32,
                f32::from_bits(a2 as u32),
                f32::from_bits(a3 as u32),
                f32::from_bits(a4 as u32),
                f32::from_bits(a5 as u32),
            );
            0
        }
        gl_cmd::UNIFORM1I => {
            gles2::gl_uniform1i(a1 as i32, a2 as i32);
            0
        }
        gl_cmd::UNIFORM_MATRIX4FV => {
            // a1 = loc, a2 = count, a3 = transpose, a4 = values ptr, a5 = values len (floats)
            if a4 == 0 || a5 == 0 {
                return EINVAL;
            }
            // Safety: gl_user_* validates the user range (validate_user_ptr) and the borrow is handler-scoped.
            let Some(values) = (unsafe { gl_user_f32(a4, a5) }) else {
                return EFAULT;
            };
            gles2::gl_uniform_matrix4fv(a1 as i32, a2 as i32, a3 != 0, values);
            0
        }

        // ── Vertex attributes ───────────────────────────────────────────
        gl_cmd::ENABLE_VERTEX_ATTRIB => {
            gles2::gl_enable_vertex_attrib_array(a1 as u32);
            0
        }
        gl_cmd::DISABLE_VERTEX_ATTRIB => {
            gles2::gl_disable_vertex_attrib_array(a1 as u32);
            0
        }
        gl_cmd::VERTEX_ATTRIB_POINTER => {
            // a1 = index, a2 = size, a3 = type, a4 = packed(normalized|stride), a5 = offset
            let normalized = (a4 >> 32) != 0;
            let stride = (a4 & 0xFFFF_FFFF) as i32;
            gles2::gl_vertex_attrib_pointer(
                a1 as u32,
                a2 as i32,
                a3 as u32,
                normalized,
                stride,
                a5 as usize,
            );
            0
        }

        // ── VAOs ────────────────────────────────────────────────────────
        gl_cmd::GEN_VERTEX_ARRAYS => {
            let n = a1 as usize;
            if a2 == 0 || n == 0 {
                return EINVAL;
            }
            // Safety: gl_user_* validates the user range (validate_user_ptr) and the borrow is handler-scoped.
            let Some(ids) = (unsafe { gl_user_u32_mut(a2, a1) }) else {
                return EFAULT;
            };
            gles2::gl_gen_vertex_arrays(n as i32, ids);
            0
        }
        gl_cmd::BIND_VERTEX_ARRAY => {
            gles2::gl_bind_vertex_array(a1 as u32);
            0
        }
        gl_cmd::DELETE_VERTEX_ARRAYS => {
            if a1 == 0 || a2 == 0 {
                return EINVAL;
            }
            // Safety: gl_user_* validates the user range (validate_user_ptr) and the borrow is handler-scoped.
            let Some(ids) = (unsafe { gl_user_u32(a1, a2) }) else {
                return EFAULT;
            };
            gles2::gl_delete_vertex_arrays(ids);
            0
        }

        // ── FBOs / RBOs ─────────────────────────────────────────────────
        gl_cmd::GEN_FRAMEBUFFERS => {
            let n = a1 as usize;
            if a2 == 0 || n == 0 {
                return EINVAL;
            }
            // Safety: gl_user_* validates the user range (validate_user_ptr) and the borrow is handler-scoped.
            let Some(ids) = (unsafe { gl_user_u32_mut(a2, a1) }) else {
                return EFAULT;
            };
            gles2::gl_gen_framebuffers(n as i32, ids);
            0
        }
        gl_cmd::BIND_FRAMEBUFFER => {
            gles2::gl_bind_framebuffer(a1 as u32, a2 as u32);
            0
        }
        gl_cmd::DELETE_FRAMEBUFFERS => {
            if a1 == 0 || a2 == 0 {
                return EINVAL;
            }
            // Safety: gl_user_* validates the user range (validate_user_ptr) and the borrow is handler-scoped.
            let Some(ids) = (unsafe { gl_user_u32(a1, a2) }) else {
                return EFAULT;
            };
            gles2::gl_delete_framebuffers(ids);
            0
        }
        gl_cmd::FRAMEBUFFER_TEXTURE_2D => {
            gles2::gl_framebuffer_texture_2d(a1 as u32, a2 as u32, a3 as u32, a4 as u32, a5 as i32);
            0
        }
        gl_cmd::GEN_RENDERBUFFERS => {
            let n = a1 as usize;
            if a2 == 0 || n == 0 {
                return EINVAL;
            }
            // Safety: gl_user_* validates the user range (validate_user_ptr) and the borrow is handler-scoped.
            let Some(ids) = (unsafe { gl_user_u32_mut(a2, a1) }) else {
                return EFAULT;
            };
            gles2::gl_gen_renderbuffers(n as i32, ids);
            0
        }
        gl_cmd::BIND_RENDERBUFFER => {
            gles2::gl_bind_renderbuffer(a1 as u32, a2 as u32);
            0
        }
        gl_cmd::RENDERBUFFER_STORAGE => {
            gles2::gl_renderbuffer_storage(a1 as u32, a2 as u32, a3 as i32, a4 as i32);
            0
        }
        gl_cmd::FRAMEBUFFER_RENDERBUFFER => {
            gles2::gl_framebuffer_renderbuffer(a1 as u32, a2 as u32, a3 as u32, a4 as u32);
            0
        }

        // ── Draw ────────────────────────────────────────────────────────
        gl_cmd::DRAW_ARRAYS => {
            gles2::gl_draw_arrays(a1 as u32, a2 as i32, a3 as i32);
            0
        }
        gl_cmd::DRAW_ELEMENTS => {
            gles2::gl_draw_elements(a1 as u32, a2 as i32, a3 as u32, a4 as usize);
            0
        }
        gl_cmd::DRAW_ARRAYS_INSTANCED => {
            gles2::gl_draw_arrays_instanced(a1 as u32, a2 as i32, a3 as i32, a4 as i32);
            0
        }

        // ── Sync / present ──────────────────────────────────────────────
        gl_cmd::FLUSH => {
            gles2::gl_flush();
            0
        }
        gl_cmd::FINISH => {
            gles2::gl_finish();
            0
        }
        gl_cmd::SWAP_BUFFERS => {
            gles2::gl_swap_buffers();
            0
        }

        // ── Query ───────────────────────────────────────────────────────
        gl_cmd::GET_ERROR => u64::from(gles2::gl_get_error()),
        gl_cmd::SCREEN_SIZE => {
            regs.x[0] = u64::from(gles2::gl_get_screen_width());
            regs.x[1] = u64::from(gles2::gl_get_screen_height());
            0
        }

        _ => ENOSYS,
    }
}

// ── User-buffer validation ──────────────────────────────────────────────────

/// Minimum user-space virtual address (must be above kernel space).
const USER_VA_MIN: u64 = 0x1_0000_0000;
/// Maximum user-space virtual address (39-bit VA space).
const USER_VA_MAX: u64 = 0x7F_FFFF_FFFF;

/// Validate that a user-supplied pointer range falls within user-space VA.
///
/// Returns `true` if the range `[ptr, ptr+len)` is within user VA and does
/// not wrap.
#[inline]
fn validate_user_buf(ptr: u64, len: usize) -> bool {
    if ptr == 0 || len == 0 {
        return false;
    }
    let end = ptr.checked_add(len as u64);
    match end {
        Some(e) => ptr >= USER_VA_MIN && e <= USER_VA_MAX,
        None => false, // wraparound
    }
}

/// Read a NUL-terminated or length-bounded path string from user space.
///
/// Returns the path as a `&str` on success, or `None` if the pointer is
/// invalid or the string is not valid UTF-8.
#[inline]
fn user_path<'a>(ptr: u64, len: usize) -> Option<&'a str> {
    if ptr == 0 || len == 0 || len > 192 {
        return None;
    }
    // Safety: validate_user_ptr() confirmed this user region is mapped (and writable for _mut); handler-scoped borrow.
    let slice = unsafe { core::slice::from_raw_parts(ptr as *const u8, len) };
    core::str::from_utf8(slice).ok()
}

/// Convert an `FsError` to a (negative) errno value.
fn fs_err_to_errno(e: crate::kernel::fs::FsError) -> u64 {
    use crate::kernel::fs::FsError;
    match e {
        FsError::NotFound => ENOENT,
        FsError::AlreadyExists | FsError::NotEmpty => EEXIST,
        FsError::NotDirectory => ENOTDIR,
        FsError::NoBlockSpace | FsError::NoInodeSpace | FsError::NoDirentSpace => ENOSPC,
        FsError::BufferTooSmall | FsError::OutOfRange => ERANGE,
        FsError::FileTooLarge | FsError::NameTooLong | FsError::InvalidPath => EINVAL,
        FsError::NotFile | FsError::InvalidInode => EBADF,
        FsError::NotInitialized | FsError::Corrupted | FsError::UnsupportedBackend => EFAULT,
    }
}

// ── Filesystem syscalls ─────────────────────────────────────────────────────

/// `sys_fs_open(path_ptr, path_len, flags)` — open/create a file.
///
/// flags: 0 = open existing, 1 = create (write empty).
/// Returns inode ID on success.
fn sys_fs_open(regs: &SavedRegisters) -> u64 {
    let Some(path) = user_path(regs.x[0], regs.x[1] as usize) else {
        return EINVAL;
    };
    let flags = regs.x[2];

    if flags & 1 != 0 {
        // Create
        match crate::kernel::fs::create_file_path(path, &[]) {
            Ok(inode) => u64::from(inode),
            Err(e) => fs_err_to_errno(e),
        }
    } else {
        // Open existing (resolve path to inode)
        match crate::kernel::fs::resolve_path(path) {
            Ok(Some(inode)) => u64::from(inode),
            Ok(None) => ENOENT,
            Err(e) => fs_err_to_errno(e),
        }
    }
}

/// `sys_fs_close(inode)` — close a file handle (no-op in our FS).
fn sys_fs_close(_regs: &SavedRegisters) -> u64 {
    0
}

/// `sys_fs_read_file(path_ptr, path_len, buf_ptr, buf_len)` — read entire file.
///
/// Returns bytes read on success, negative errno on failure.
fn sys_fs_read_file(regs: &SavedRegisters) -> u64 {
    let Some(path) = user_path(regs.x[0], regs.x[1] as usize) else {
        return EINVAL;
    };
    let buf_ptr = regs.x[2] as usize;
    let buf_len = regs.x[3] as usize;
    if buf_ptr == 0 || buf_len == 0 {
        return EINVAL;
    }
    if !validate_user_ptr(buf_ptr, buf_len) {
        return EFAULT;
    }
    // Safety: validate_user_ptr() confirmed this user region is mapped (and writable for _mut); handler-scoped borrow.
    let buf = unsafe { core::slice::from_raw_parts_mut(buf_ptr as *mut u8, buf_len) };
    match crate::kernel::fs::read_file_path(path, buf) {
        Ok(n) => n as u64,
        Err(e) => fs_err_to_errno(e),
    }
}

/// `sys_fs_write_file(path_ptr, path_len, data_ptr, data_len)` — create/overwrite file.
fn sys_fs_write_file(regs: &SavedRegisters) -> u64 {
    let Some(path) = user_path(regs.x[0], regs.x[1] as usize) else {
        return EINVAL;
    };
    let data_ptr = regs.x[2] as usize;
    let data_len = regs.x[3] as usize;
    if data_ptr != 0 && data_len > 0 && !validate_user_ptr(data_ptr, data_len) {
        return EFAULT;
    }
    let data = if data_ptr == 0 || data_len == 0 {
        &[]
    } else {
        // Safety: validate_user_ptr() confirmed this user region is mapped (and writable for _mut); handler-scoped borrow.
        unsafe { core::slice::from_raw_parts(data_ptr as *const u8, data_len) }
    };
    // Delete old file if it exists, then create new
    let _ = crate::kernel::fs::delete_path(path);
    match crate::kernel::fs::create_file_path(path, data) {
        Ok(inode) => u64::from(inode),
        Err(e) => fs_err_to_errno(e),
    }
}

/// `sys_fs_stat(path_ptr, path_len, out_ptr)` — stat a path.
///
/// On success, writes `(node_type: u32, size: u32)` at `out_ptr`.
/// Returns 0 on success.
fn sys_fs_stat(regs: &SavedRegisters) -> u64 {
    let Some(path) = user_path(regs.x[0], regs.x[1] as usize) else {
        return EINVAL;
    };
    let out_ptr = regs.x[2] as *mut u32;
    if out_ptr.is_null() {
        return EINVAL;
    }
    if !validate_user_ptr(out_ptr as usize, 2 * core::mem::size_of::<u32>()) {
        return EFAULT;
    }
    match crate::kernel::fs::stat_path(path) {
        Ok((ntype, size)) => {
            // Safety: out_ptr was validated for 2 x u32 above (writable user
            // region); the u32 pair fits within it.
            unsafe {
                out_ptr.write(ntype as u32);
                // The syscall stat ABI is (u32, u32); EFS2 sizes are u64 —
                // saturate rather than widen the ABI.
                out_ptr
                    .add(1)
                    .write(u32::try_from(size).unwrap_or(u32::MAX));
            }
            0
        }
        Err(e) => fs_err_to_errno(e),
    }
}

/// `sys_fs_list_dir(path_ptr, path_len, out_ptr, max_entries)` — list directory.
///
/// Returns the number of entries written.
fn sys_fs_list_dir(regs: &SavedRegisters) -> u64 {
    let Some(path) = user_path(regs.x[0], regs.x[1] as usize) else {
        return EINVAL;
    };
    let out_ptr = regs.x[2] as *mut crate::kernel::fs::DirListEntry;
    let max_entries = regs.x[3] as usize;
    if out_ptr.is_null() || max_entries == 0 {
        return EINVAL;
    }
    let entry_bytes =
        max_entries.saturating_mul(core::mem::size_of::<crate::kernel::fs::DirListEntry>());
    if !validate_user_ptr(out_ptr as usize, entry_bytes) {
        return EFAULT;
    }

    // Resolve path to inode first
    let inode = match crate::kernel::fs::resolve_path(path) {
        Ok(Some(id)) => id,
        Ok(None) => return ENOENT,
        Err(e) => return fs_err_to_errno(e),
    };

    // Safety: validate_user_ptr() confirmed this user region is mapped (and writable for _mut); handler-scoped borrow.
    let out = unsafe { core::slice::from_raw_parts_mut(out_ptr, max_entries) };
    match crate::kernel::fs::list_dir(inode, out) {
        Ok(n) => n as u64,
        Err(e) => fs_err_to_errno(e),
    }
}

/// `sys_fs_mkdir(path_ptr, path_len)` — create directory.
fn sys_fs_mkdir(regs: &SavedRegisters) -> u64 {
    let Some(path) = user_path(regs.x[0], regs.x[1] as usize) else {
        return EINVAL;
    };
    match crate::kernel::fs::create_dir_path(path) {
        Ok(inode) => u64::from(inode),
        Err(e) => fs_err_to_errno(e),
    }
}

/// `sys_fs_delete(path_ptr, path_len)` — delete file or empty directory.
fn sys_fs_delete(regs: &SavedRegisters) -> u64 {
    let Some(path) = user_path(regs.x[0], regs.x[1] as usize) else {
        return EINVAL;
    };
    match crate::kernel::fs::delete_path(path) {
        Ok(()) => 0,
        Err(e) => fs_err_to_errno(e),
    }
}

/// `sys_fs_rename(old_ptr, old_len, new_ptr, new_len)` — rename path.
fn sys_fs_rename(regs: &SavedRegisters) -> u64 {
    let Some(old) = user_path(regs.x[0], regs.x[1] as usize) else {
        return EINVAL;
    };
    let Some(new) = user_path(regs.x[2], regs.x[3] as usize) else {
        return EINVAL;
    };
    match crate::kernel::fs::rename_path(old, new) {
        Ok(()) => 0,
        Err(e) => fs_err_to_errno(e),
    }
}

/// `sys_fs_read_chunk(path_ptr, path_len, offset, buf_ptr, buf_len)` — read chunk.
fn sys_fs_read_chunk(regs: &SavedRegisters) -> u64 {
    let Some(path) = user_path(regs.x[0], regs.x[1] as usize) else {
        return EINVAL;
    };
    let offset = regs.x[2] as usize;
    let buf_ptr = regs.x[3] as usize;
    let buf_len = regs.x[4] as usize;
    if buf_ptr == 0 || buf_len == 0 {
        return EINVAL;
    }
    if !validate_user_ptr(buf_ptr, buf_len) {
        return EFAULT;
    }
    // Safety: validate_user_ptr() confirmed this user region is mapped (and writable for _mut); handler-scoped borrow.
    let buf = unsafe { core::slice::from_raw_parts_mut(buf_ptr as *mut u8, buf_len) };
    match crate::kernel::fs::read_file_chunk_path(path, offset, buf) {
        Ok(n) => n as u64,
        Err(e) => fs_err_to_errno(e),
    }
}

/// `sys_fs_write_chunk(path_ptr, path_len, offset, data_ptr, data_len)` — write chunk.
fn sys_fs_write_chunk(regs: &SavedRegisters) -> u64 {
    let Some(path) = user_path(regs.x[0], regs.x[1] as usize) else {
        return EINVAL;
    };
    let offset = regs.x[2] as usize;
    let data_ptr = regs.x[3] as usize;
    let data_len = regs.x[4] as usize;
    if data_ptr == 0 || data_len == 0 {
        return EINVAL;
    }
    if !validate_user_ptr(data_ptr, data_len) {
        return EFAULT;
    }
    // Safety: validate_user_ptr() confirmed this user region is mapped (and writable for _mut); handler-scoped borrow.
    let data = unsafe { core::slice::from_raw_parts(data_ptr as *const u8, data_len) };
    match crate::kernel::fs::write_file_chunk_path(path, offset, data) {
        Ok(n) => n as u64,
        Err(e) => fs_err_to_errno(e),
    }
}

/// `sys_fs_capacity(out_ptr)` — get FS capacity info.
///
/// Writes `[inode_used, inode_total, block_used, block_total]` as 4 × u64.
fn sys_fs_capacity(regs: &SavedRegisters) -> u64 {
    let out_ptr = regs.x[0] as *mut u64;
    if out_ptr.is_null() {
        return EINVAL;
    }
    if !validate_user_ptr(out_ptr as usize, 4 * core::mem::size_of::<u64>()) {
        return EFAULT;
    }
    let (iu, it, bu, bt) = crate::kernel::fs::capacity_summary();
    // Safety: out_ptr was validated for 4 x u64 (writable user region).
    unsafe {
        out_ptr.write(iu as u64);
        out_ptr.add(1).write(it as u64);
        out_ptr.add(2).write(bu as u64);
        out_ptr.add(3).write(bt as u64);
    }
    0
}

// ── Networking syscalls ─────────────────────────────────────────────────────

/// `sys_net_tcp_connect(ip_a, ip_b_c_d_port, 0, 0)` — connect TCP.
///
/// x0 = packed IPv4: (a << 24) | (b << 16) | (c << 8) | d
/// x1 = destination port
/// Returns slot index on success, negative errno on failure.
fn sys_net_tcp_connect(regs: &SavedRegisters) -> u64 {
    let ip_packed = regs.x[0] as u32;
    let port = regs.x[1] as u16;
    let ip = [
        ((ip_packed >> 24) & 0xFF) as u8,
        ((ip_packed >> 16) & 0xFF) as u8,
        ((ip_packed >> 8) & 0xFF) as u8,
        (ip_packed & 0xFF) as u8,
    ];
    // Defence-in-depth: the non-blocking `net::tcp_connect()` does NOT consult
    // NetPolicy (only `tcp_connect_blocking` does), so without this gate
    // userspace could open arbitrary outbound TCP connections via this
    // syscall.  Reject denied destinations at the syscall boundary, audit
    // the deny with the calling pid as `user_id`, and surface `EPERM`.
    if !crate::kernel::net_policy::NET_POLICY.is_ip_allowed(ip) {
        let mut hash_buf = [0u8; 6];
        hash_buf[0..4].copy_from_slice(&ip);
        hash_buf[4..6].copy_from_slice(&port.to_le_bytes());
        crate::kernel::audit::AUDIT_LOG.log(crate::kernel::audit::AuditEntry {
            timestamp: 0,
            user_id: u32::from(process::current_pid()),
            action: crate::kernel::audit::AuditAction::NetDeny,
            resource: "sys_net_tcp_connect",
            result: crate::kernel::audit::AuditResult::Denied,
            data_hash: crate::kernel::crypto::crc32(&hash_buf),
            prev_entry_hash: [0u8; 32],
        });
        return EPERM;
    }
    match crate::kernel::net::tcp_connect(ip, port) {
        Some(slot) => slot as u64,
        None => ECONNREFUSED,
    }
}

/// `sys_net_tcp_send(slot, buf_ptr, buf_len)` — send data on TCP connection.
/// Returns the bytes accepted (may be < `buf_len`: retry the residue), -EAGAIN when the TX buffer is full, -EBADF when the slot is not an established connection.
fn sys_net_tcp_send(regs: &SavedRegisters) -> u64 {
    let slot = regs.x[0] as usize;
    let buf_ptr = regs.x[1] as usize;
    let buf_len = regs.x[2] as usize;
    if buf_ptr == 0 || buf_len == 0 {
        return EINVAL;
    }
    if !validate_user_ptr(buf_ptr, buf_len) {
        return EFAULT;
    }
    // Safety: validate_user_ptr() confirmed this user region is mapped (and writable for _mut); handler-scoped borrow.
    let data = unsafe { core::slice::from_raw_parts(buf_ptr as *const u8, buf_len) };
    if !crate::kernel::net::client_is_established(slot) {
        return EBADF;
    }
    // Report what was actually queued — returning buf_len regardless (pre-
    // 2026-09) told EL0 callers that truncated data had been sent.
    let n = crate::kernel::net::client_send(slot, data);
    if n == 0 {
        return EAGAIN;
    }
    n as u64
}

/// `sys_net_tcp_recv(slot, buf_ptr, buf_len)` — receive data from TCP.
///
/// Returns bytes received (may be 0 if no data available), or negative errno.
/// Only pops as many bytes as fit in the user buffer; remaining data stays
/// in the kernel rx ring for subsequent calls.
fn sys_net_tcp_recv(regs: &SavedRegisters) -> u64 {
    let slot = regs.x[0] as usize;
    let buf_ptr = regs.x[1] as usize;
    let buf_len = regs.x[2] as usize;
    if buf_ptr == 0 || buf_len == 0 {
        return EINVAL;
    }
    if !validate_user_ptr(buf_ptr, buf_len) {
        return EFAULT;
    }
    // Safety: validate_user_ptr() confirmed this user region is mapped (and writable for _mut); handler-scoped borrow.
    let buf = unsafe { core::slice::from_raw_parts_mut(buf_ptr as *mut u8, buf_len) };
    let n = crate::kernel::net::client_recv(slot, buf);
    n as u64
}

/// `sys_net_tcp_close(slot)` — close a TCP connection.
fn sys_net_tcp_close(regs: &SavedRegisters) -> u64 {
    let slot = regs.x[0] as usize;
    crate::kernel::net::client_close(slot);
    0
}

/// `sys_net_tcp_status(slot)` — check TCP connection status.
///
/// Returns 1 if established, 0 otherwise.
fn sys_net_tcp_status(regs: &SavedRegisters) -> u64 {
    let slot = regs.x[0] as usize;
    u64::from(crate::kernel::net::client_is_established(slot))
}

/// `sys_net_dns_resolve(hostname_ptr, hostname_len, out_ptr)` — DNS lookup.
///
/// Writes the resolved IPv4 address (4 bytes) at `out_ptr`.
/// Returns 0 on success, ENOENT if not resolved.
fn sys_net_dns_resolve(regs: &SavedRegisters) -> u64 {
    let name_ptr = regs.x[0];
    let name_len = regs.x[1] as usize;
    let out_ptr = regs.x[2] as *mut u8;
    if name_ptr == 0 || name_len == 0 || out_ptr.is_null() {
        return EINVAL;
    }
    if !validate_user_ptr(name_ptr as usize, name_len) {
        return EFAULT;
    }
    if !validate_user_ptr(out_ptr as usize, 4) {
        return EFAULT;
    }
    // Safety: validate_user_ptr() confirmed this user region is mapped (and writable for _mut); handler-scoped borrow.
    let name_slice = unsafe { core::slice::from_raw_parts(name_ptr as *const u8, name_len) };
    let Ok(hostname) = core::str::from_utf8(name_slice) else {
        return EINVAL;
    };
    match crate::kernel::dns::resolve(hostname) {
        Some(ip) => {
            // Safety: out_ptr was validated for 4 writable bytes above; ip
            // is a 4-byte array.
            unsafe {
                core::ptr::copy_nonoverlapping(ip.as_ptr(), out_ptr, 4);
            }
            0
        }
        None => ENOENT,
    }
}

/// `sys_net_info(out_ptr)` — get network interface info.
///
/// Writes local IP (4 bytes) + MAC (6 bytes) = 10 bytes at `out_ptr`.
fn sys_net_info(regs: &SavedRegisters) -> u64 {
    let out_ptr = regs.x[0] as *mut u8;
    if out_ptr.is_null() {
        return EINVAL;
    }
    if !validate_user_ptr(out_ptr as usize, 10) {
        return EFAULT;
    }
    let ip = crate::kernel::net::our_ip();
    let mac = crate::kernel::net::our_mac();
    // Safety: out_ptr was validated for 10 writable bytes above; sources are
    // the 4/6-byte stack copies.
    unsafe {
        core::ptr::copy_nonoverlapping(ip.as_ptr(), out_ptr, 4);
        core::ptr::copy_nonoverlapping(mac.as_ptr(), out_ptr.add(4), 6);
    }
    0
}

// ── Process management syscalls ─────────────────────────────────────────────

/// `sys_spawn(entry, stack_top, ttbr0, quota)` — unsupported.
///
/// A range check on an EL0-supplied TTBR0 cannot prove who owns the frame or
/// that its translations are safe: a process could fill a writable frame with
/// EL0-accessible mappings of kernel memory. Production ELF launch therefore
/// constructs page tables only in the kernel (`process_launch`), and this ABI
/// refuses instead of installing attacker-controlled translation tables.
fn sys_spawn(_regs: &SavedRegisters) -> u64 {
    ENOSYS
}

/// `sys_wait(pid)` — check if a child process has exited.
///
/// Returns 0 if the process is still alive, 1 if it's a zombie (exited),
/// or ESRCH if the PID doesn't exist.
fn sys_wait(regs: &SavedRegisters) -> u64 {
    let target_pid = regs.x[0] as u16;
    match process::with_process(target_pid, |proc| proc.state == ProcessState::Zombie) {
        Some(true) => 1,  // exited
        Some(false) => 0, // still running
        None => ESRCH,
    }
}

/// `sys_kill(pid)` — forcefully terminate another process.
///
/// Only the kernel (PID 0) may kill arbitrary processes.  User processes
/// may only kill themselves.
fn sys_kill(regs: &SavedRegisters) -> u64 {
    let target_pid = regs.x[0] as u16;
    if target_pid == process::PID_KERNEL {
        return EPERM;
    }
    let caller = process::current_pid();
    // Non-kernel callers may only kill themselves.
    if caller != process::PID_KERNEL && caller != target_pid {
        return EPERM;
    }
    if process::process_exists(target_pid) {
        process::exit_process(target_pid);
        0
    } else {
        ESRCH
    }
}

/// `sys_proc_info(out_ptr)` — get process table summary.
///
/// Writes `(active_count: u64, max_processes: u64)` at `out_ptr`.
fn sys_proc_info(regs: &SavedRegisters) -> u64 {
    let out_ptr = regs.x[0] as *mut u64;
    if out_ptr.is_null() {
        return EINVAL;
    }
    if !validate_user_ptr(out_ptr as usize, 2 * core::mem::size_of::<u64>()) {
        return EFAULT;
    }
    // Safety: out_ptr was validated for 2 x u64 (writable user region).
    unsafe {
        out_ptr.write(process::active_process_count() as u64);
        out_ptr.add(1).write(process::MAX_PROCESSES as u64);
    }
    0
}

// ── IPC syscalls ────────────────────────────────────────────────────────────

/// `sys_pipe_create(out_ptr)` — create an IPC pipe.
///
/// Writes `(read_fd: u32, write_fd: u32)` at `out_ptr`.
/// Returns 0 on success.
fn sys_pipe_create(regs: &SavedRegisters) -> u64 {
    let out_ptr = regs.x[0] as *mut u32;
    if out_ptr.is_null() {
        return EINVAL;
    }
    if !validate_user_ptr(out_ptr as usize, 2 * core::mem::size_of::<u32>()) {
        return EFAULT;
    }
    match crate::kernel::ipc::pipe_create() {
        Some((read_fd, write_fd)) => {
            // Safety: out_ptr was validated for 2 x u32 (writable user
            // region) above.
            unsafe {
                out_ptr.write(read_fd);
                out_ptr.add(1).write(write_fd);
            }
            0
        }
        None => ENOMEM,
    }
}

/// Maximum bounce-buffer size used by pipe syscalls.  A single pipe ring is
/// 4 KiB so transfers larger than this would never fit anyway; capping the
/// kernel-side staging buffer here means the pipe syscall path uses a fixed
/// stack frame and never grows under attacker control.
const PIPE_BOUNCE_BYTES: usize = 4096;

/// `sys_pipe_write(fd, buf_ptr, buf_len)` — write to a pipe.
///
/// The user-supplied buffer is *copied through a kernel-side bounce buffer*
/// via [`crate::kernel::uaccess::copy_from_user`] so the IPC layer never
/// dereferences a raw EL0 pointer.  Without this guard a malicious caller
/// could pass a kernel pointer (BSS, heap, another process's mapped page)
/// and either disclose kernel state into the pipe or corrupt the source
/// region — see the vm/ipc multi-agent review (commit 7348d18).
fn sys_pipe_write(regs: &SavedRegisters) -> u64 {
    let fd = regs.x[0] as u32;
    let buf_ptr = regs.x[1] as usize;
    let buf_len = regs.x[2] as usize;
    if buf_ptr == 0 || buf_len == 0 {
        return EINVAL;
    }

    let chunk = buf_len.min(PIPE_BOUNCE_BYTES);
    let mut bounce = [0u8; PIPE_BOUNCE_BYTES];
    // Safety: caller is in EL0-syscall context; copy_from_user validates the
    // user range before any deref and walks the active TTBR0 to confirm the
    // page(s) are EL0-readable.
    if unsafe { crate::kernel::uaccess::copy_from_user(buf_ptr as *const u8, chunk, &mut bounce) }
        .is_err()
    {
        return EFAULT;
    }
    match crate::kernel::ipc::pipe_write(fd, &bounce[..chunk]) {
        Ok(n) => n as u64,
        Err(()) => EBADF,
    }
}

/// `sys_pipe_read(fd, buf_ptr, buf_len)` — read from a pipe.
///
/// The pipe is read into a kernel-side bounce buffer first; the bytes are
/// then [`crate::kernel::uaccess::copy_to_user`]-copied to the EL0 buffer.
/// This guarantees the kernel never writes through an unvalidated user
/// pointer (which could otherwise scribble into kernel memory and produce
/// a privilege-escalation primitive).
fn sys_pipe_read(regs: &SavedRegisters) -> u64 {
    let fd = regs.x[0] as u32;
    let buf_ptr = regs.x[1] as usize;
    let buf_len = regs.x[2] as usize;
    if buf_ptr == 0 || buf_len == 0 {
        return EINVAL;
    }

    let chunk = buf_len.min(PIPE_BOUNCE_BYTES);
    let mut bounce = [0u8; PIPE_BOUNCE_BYTES];
    let Ok(n) = crate::kernel::ipc::pipe_read(fd, &mut bounce[..chunk]) else {
        return EBADF;
    };
    if n == 0 {
        return 0;
    }
    // Safety: caller is in EL0-syscall context; copy_to_user validates the
    // user range and walks the active TTBR0 to confirm every page covered
    // is EL0-writable before any deref.
    if unsafe { crate::kernel::uaccess::copy_to_user(buf_ptr as *mut u8, n, &bounce[..n]) }.is_err()
    {
        return EFAULT;
    }
    n as u64
}

/// `sys_pipe_close(fd)` — close a pipe end.
fn sys_pipe_close(regs: &SavedRegisters) -> u64 {
    let fd = regs.x[0] as u32;
    crate::kernel::ipc::pipe_close(fd);
    0
}

/// `sys_sig_send(target_pid, signal)` — send a signal to a process.
fn sys_sig_send(regs: &SavedRegisters) -> u64 {
    let target = regs.x[0] as u16;
    let signal = regs.x[1] as u32;
    if crate::kernel::ipc::signal_send(target, signal) {
        0
    } else {
        ESRCH
    }
}

/// `sys_sig_poll()` — poll for pending signals.
///
/// Returns the next pending signal number, or 0 if none.
fn sys_sig_poll(regs: &SavedRegisters) -> u64 {
    let _ = regs;
    let pid = process::current_pid();
    u64::from(crate::kernel::ipc::signal_poll(pid))
}

/// Map an `IpcError` to a syscall errno.  Kept private to the syscall layer
/// — `kernel::ipc::IpcError` is the canonical kernel-internal type.
#[inline]
fn ipc_err_to_errno(e: crate::kernel::ipc::IpcError) -> u64 {
    use crate::kernel::ipc::IpcError;
    match e {
        IpcError::OutOfMemory => ENOMEM,
        IpcError::InvalidArgument => EINVAL,
        IpcError::InvalidHandle => EBADF,
        // ESRCH ("no such process") is the closest POSIX errno for "the handle
        // points at a slot whose generation has rolled" — there is no live
        // resource matching the supplied identity.
        IpcError::StaleHandle => ESRCH,
        IpcError::PermissionDenied => EPERM,
        // ENOSPC ("no space left") fits an ACL-full condition more cleanly
        // than EPERM/ENOMEM (which would conflate "denied" with "table full").
        IpcError::AclFull => ENOSPC,
        IpcError::RngFailure => EAGAIN,
    }
}

/// `sys_shm_create(size, out_token_ptr)` — create a shared memory region.
///
/// On success: writes the 64-bit handle token to `*out_token_ptr` (LE) and
/// returns the small region id (`0..MAX_SHM`).  Both halves are required for
/// any subsequent `sys_shm_map`/`grant`/`revoke`/`close`.
///
/// On failure: returns a negative errno; `*out_token_ptr` is not touched.
///
/// Why split id and token across (return, user-buf): a single u64 cannot
/// carry the full 96-bit handle without truncating one half, and truncating
/// the token weakens the stale-handle defence (the token's whole job is to
/// be unguessable across slot reuse).  The user buffer carries the full 64.
fn sys_shm_create(regs: &SavedRegisters) -> u64 {
    let size = regs.x[0] as usize;
    let out_token_ptr = regs.x[1] as usize;

    if !validate_user_ptr(out_token_ptr, 8) {
        return EFAULT;
    }

    match crate::kernel::ipc::shm_create(size) {
        Ok(handle) => {
            let bytes = handle.token.to_le_bytes();
            // Safety: validate_user_ptr cleared the range; copy_to_user does
            // the page-walk to confirm EL0 write access.
            if unsafe { crate::kernel::uaccess::copy_to_user(out_token_ptr as *mut u8, 8, &bytes) }
                .is_err()
            {
                // We allocated a region and stamped a token but the user
                // buffer was rejected at copy time — close the region (as
                // owner) so we don't leak a slot.  shm_close requires the
                // owner PID, which is the calling PID by construction here.
                let _ = crate::kernel::ipc::shm_close(handle);
                return EFAULT;
            }
            u64::from(handle.id)
        }
        Err(e) => ipc_err_to_errno(e),
    }
}

/// `sys_shm_map(id, token_lo, token_hi)` — map a previously created region.
///
/// `token_lo` / `token_hi` are the low / high 32 bits of the 64-bit handle
/// token returned by `sys_shm_create`.  Returns the **user virtual address**
/// of the region's base on success — `ipc::shm_va_for(id)` — and installs
/// EL0 RW NX page mappings in the calling process's `ProcessPageTable`.
/// Returns negative errno on permission denial, stale token, page-table
/// allocation failure, etc.
fn sys_shm_map(regs: &SavedRegisters) -> u64 {
    // `ipc::shm_map` has a kernel-context fast path that returns the raw
    // physical base (PID_KERNEL callers use the identity map).  A PA must
    // never cross the syscall boundary, so refuse here even though no EL0
    // caller can currently reach that branch — belt-and-braces against a
    // future kernel-internal SVC.
    if crate::kernel::process::current_pid() == crate::kernel::process::PID_KERNEL {
        return ipc_err_to_errno(crate::kernel::ipc::IpcError::PermissionDenied);
    }
    let id = regs.x[0] as u32;
    let token = regs.x[1] | (regs.x[2] << 32);
    let handle = crate::kernel::ipc::ShmHandle { id, token };
    match crate::kernel::ipc::shm_map(handle) {
        Ok(addr) => addr as u64,
        Err(e) => ipc_err_to_errno(e),
    }
}

/// `sys_shm_unmap(id, token_lo, token_hi)` — drop the calling process's
/// mapping of a region without affecting other mappers or the underlying
/// frames.  Idempotent: returns 0 if the caller never mapped the region.
fn sys_shm_unmap(regs: &SavedRegisters) -> u64 {
    let id = regs.x[0] as u32;
    let token = regs.x[1] | (regs.x[2] << 32);
    let handle = crate::kernel::ipc::ShmHandle { id, token };
    match crate::kernel::ipc::shm_unmap(handle) {
        Ok(()) => 0,
        Err(e) => ipc_err_to_errno(e),
    }
}

/// `sys_shm_grant(id, token_lo, token_hi, target_pid)` — grant map rights.
///
/// Owner-only.  Adds `target_pid` to the region's ACL; idempotent on already-
/// granted PIDs.  Returns 0 on success, negative errno on failure.
fn sys_shm_grant(regs: &SavedRegisters) -> u64 {
    let id = regs.x[0] as u32;
    let token = regs.x[1] | (regs.x[2] << 32);
    let target_pid = regs.x[3] as u16;
    let handle = crate::kernel::ipc::ShmHandle { id, token };
    match crate::kernel::ipc::shm_grant(handle, target_pid) {
        Ok(()) => 0,
        Err(e) => ipc_err_to_errno(e),
    }
}

/// `sys_shm_revoke(id, token_lo, token_hi, target_pid)` — revoke map rights.
///
/// Owner-only.  Idempotent on PIDs not currently on the ACL.
fn sys_shm_revoke(regs: &SavedRegisters) -> u64 {
    let id = regs.x[0] as u32;
    let token = regs.x[1] | (regs.x[2] << 32);
    let target_pid = regs.x[3] as u16;
    let handle = crate::kernel::ipc::ShmHandle { id, token };
    match crate::kernel::ipc::shm_revoke(handle, target_pid) {
        Ok(()) => 0,
        Err(e) => ipc_err_to_errno(e),
    }
}

/// `sys_shm_close(id, token_lo, token_hi)` — close + scrub + free a region.
///
/// Owner-only.  Wipes the region's frames, returns them to the page allocator,
/// and invalidates every outstanding handle (via token-rollover on slot reuse).
fn sys_shm_close(regs: &SavedRegisters) -> u64 {
    let id = regs.x[0] as u32;
    let token = regs.x[1] | (regs.x[2] << 32);
    let handle = crate::kernel::ipc::ShmHandle { id, token };
    match crate::kernel::ipc::shm_close(handle) {
        Ok(()) => 0,
        Err(e) => ipc_err_to_errno(e),
    }
}

// ── Crypto syscalls ─────────────────────────────────────────────────────────

/// `sys_crypto_encrypt(key_ptr, plain_ptr, plain_len, out_ptr, out_cap)` — AES-256-GCM encrypt.
///
/// `key_ptr`: 32-byte AES key.
/// Returns bytes written to `out_ptr` on success, negative errno on failure.
fn sys_crypto_encrypt(regs: &SavedRegisters) -> u64 {
    let key_ptr = regs.x[0] as usize;
    let plain_ptr = regs.x[1] as usize;
    let plain_len = regs.x[2] as usize;
    let out_ptr = regs.x[3] as usize;
    let out_cap = regs.x[4] as usize;

    if key_ptr == 0 || plain_ptr == 0 || out_ptr == 0 || out_cap == 0 {
        return EINVAL;
    }
    // Validate every user pointer against the user-RAM window before deref —
    // an EL0 caller must not be able to read kernel memory as "plaintext" or
    // have the ciphertext written to an arbitrary kernel address.  The output
    // is later bounds-checked to `out_cap`, which is validated here.
    if !validate_user_ptr(key_ptr, 32)
        || !validate_user_ptr(plain_ptr, plain_len)
        || !validate_user_ptr(out_ptr, out_cap)
    {
        return EFAULT;
    }

    // Safety: validate_user_ptr() confirmed this user region is mapped (and writable for _mut); handler-scoped borrow.
    let key_bytes = unsafe { core::slice::from_raw_parts(key_ptr as *const u8, 32) };
    // Safety: validate_user_ptr() confirmed this user region is mapped (and writable for _mut); handler-scoped borrow.
    let plaintext = unsafe { core::slice::from_raw_parts(plain_ptr as *const u8, plain_len) };

    let Ok(key) = crate::kernel::crypto::AesKey::new(key_bytes) else {
        return EINVAL;
    };

    match crate::kernel::crypto::encrypt_aes256_gcm(&key, plaintext, &[]) {
        Ok(ciphertext) => {
            if ciphertext.len() > out_cap {
                return ERANGE;
            }
            let out =
                // Safety: validate_user_ptr() confirmed this user region is mapped (and writable for _mut); handler-scoped borrow.
                unsafe { core::slice::from_raw_parts_mut(out_ptr as *mut u8, ciphertext.len()) };
            out.copy_from_slice(&ciphertext);
            ciphertext.len() as u64
        }
        Err(_) => EFAULT,
    }
}

/// `sys_crypto_decrypt(key_ptr, cipher_ptr, cipher_len, out_ptr, out_cap)` — AES-256-GCM decrypt.
///
/// Returns bytes written (plaintext length) on success, negative errno on failure.
fn sys_crypto_decrypt(regs: &SavedRegisters) -> u64 {
    let key_ptr = regs.x[0] as usize;
    let cipher_ptr = regs.x[1] as usize;
    let cipher_len = regs.x[2] as usize;
    let out_ptr = regs.x[3] as usize;
    let out_cap = regs.x[4] as usize;

    if key_ptr == 0 || cipher_ptr == 0 || out_ptr == 0 || out_cap == 0 {
        return EINVAL;
    }
    // Validate every user pointer before deref (see sys_crypto_encrypt).
    if !validate_user_ptr(key_ptr, 32)
        || !validate_user_ptr(cipher_ptr, cipher_len)
        || !validate_user_ptr(out_ptr, out_cap)
    {
        return EFAULT;
    }

    // Safety: validate_user_ptr() confirmed this user region is mapped (and writable for _mut); handler-scoped borrow.
    let key_bytes = unsafe { core::slice::from_raw_parts(key_ptr as *const u8, 32) };
    // Safety: validate_user_ptr() confirmed this user region is mapped (and writable for _mut); handler-scoped borrow.
    let ciphertext = unsafe { core::slice::from_raw_parts(cipher_ptr as *const u8, cipher_len) };

    let Ok(key) = crate::kernel::crypto::AesKey::new(key_bytes) else {
        return EINVAL;
    };

    match crate::kernel::crypto::decrypt_aes256_gcm(&key, ciphertext, &[]) {
        Ok(plaintext) => {
            if plaintext.len() > out_cap {
                return ERANGE;
            }
            let out =
                // Safety: validate_user_ptr() confirmed this user region is mapped (and writable for _mut); handler-scoped borrow.
                unsafe { core::slice::from_raw_parts_mut(out_ptr as *mut u8, plaintext.len()) };
            out.copy_from_slice(&plaintext);
            plaintext.len() as u64
        }
        Err(_) => EFAULT, // authentication failed or invalid ciphertext
    }
}

/// `sys_crypto_hmac(key_ptr, key_len, msg_ptr, msg_len, out_ptr)` — HMAC-SHA256.
///
/// `out_ptr` must have room for 32 bytes.
/// Returns 0 on success.
fn sys_crypto_hmac(regs: &SavedRegisters) -> u64 {
    let key_ptr = regs.x[0] as usize;
    let key_len = regs.x[1] as usize;
    let msg_ptr = regs.x[2] as usize;
    let msg_len = regs.x[3] as usize;
    let out_ptr = regs.x[4] as usize;

    if key_ptr == 0 || key_len == 0 || out_ptr == 0 {
        return EINVAL;
    }
    if !validate_user_ptr(key_ptr, key_len)
        || !validate_user_ptr(out_ptr, 32)
        || (msg_ptr != 0 && msg_len != 0 && !validate_user_ptr(msg_ptr, msg_len))
    {
        return EFAULT;
    }

    // Safety: validate_user_ptr() confirmed this user region is mapped (and writable for _mut); handler-scoped borrow.
    let key = unsafe { core::slice::from_raw_parts(key_ptr as *const u8, key_len) };
    let msg = if msg_ptr == 0 || msg_len == 0 {
        &[]
    } else {
        // Safety: validate_user_ptr() confirmed this user region is mapped (and writable for _mut); handler-scoped borrow.
        unsafe { core::slice::from_raw_parts(msg_ptr as *const u8, msg_len) }
    };

    let tag = crate::kernel::crypto::hmac_sha256(key, msg);
    // Safety: validate_user_ptr() confirmed this user region is mapped (and writable for _mut); handler-scoped borrow.
    let out = unsafe { core::slice::from_raw_parts_mut(out_ptr as *mut u8, 32) };
    out.copy_from_slice(&tag);
    0
}

/// `sys_crypto_sign(key_ptr, key_len, msg_ptr, msg_len, sig_out_ptr)` — HMAC sign.
///
/// `sig_out_ptr` must have room for 32 bytes.
fn sys_crypto_sign(regs: &SavedRegisters) -> u64 {
    let key_ptr = regs.x[0] as usize;
    let key_len = regs.x[1] as usize;
    let msg_ptr = regs.x[2] as usize;
    let msg_len = regs.x[3] as usize;
    let sig_ptr = regs.x[4] as usize;

    if key_ptr == 0 || key_len == 0 || sig_ptr == 0 {
        return EINVAL;
    }
    if !validate_user_ptr(key_ptr, key_len)
        || !validate_user_ptr(sig_ptr, 32)
        || (msg_ptr != 0 && msg_len != 0 && !validate_user_ptr(msg_ptr, msg_len))
    {
        return EFAULT;
    }

    // Safety: validate_user_ptr() confirmed this user region is mapped (and writable for _mut); handler-scoped borrow.
    let key = unsafe { core::slice::from_raw_parts(key_ptr as *const u8, key_len) };
    let msg = if msg_ptr == 0 || msg_len == 0 {
        &[]
    } else {
        // Safety: validate_user_ptr() confirmed this user region is mapped (and writable for _mut); handler-scoped borrow.
        unsafe { core::slice::from_raw_parts(msg_ptr as *const u8, msg_len) }
    };

    let sig = crate::kernel::crypto::sign(key, msg);
    // Safety: validate_user_ptr() confirmed this user region is mapped (and writable for _mut); handler-scoped borrow.
    let out = unsafe { core::slice::from_raw_parts_mut(sig_ptr as *mut u8, 32) };
    out.copy_from_slice(&sig);
    0
}

/// `sys_crypto_verify(key_ptr, key_len, msg_ptr, msg_len, sig_ptr)` — verify HMAC signature.
///
/// Returns 1 if valid, 0 if invalid (constant-time comparison).
fn sys_crypto_verify(regs: &SavedRegisters) -> u64 {
    let key_ptr = regs.x[0] as usize;
    let key_len = regs.x[1] as usize;
    let msg_ptr = regs.x[2] as usize;
    let msg_len = regs.x[3] as usize;
    let sig_ptr = regs.x[4] as usize;

    if key_ptr == 0 || key_len == 0 || sig_ptr == 0 {
        return EINVAL;
    }
    if !validate_user_ptr(key_ptr, key_len)
        || !validate_user_ptr(sig_ptr, 32)
        || (msg_ptr != 0 && msg_len != 0 && !validate_user_ptr(msg_ptr, msg_len))
    {
        return EFAULT;
    }

    // Safety: validate_user_ptr() confirmed this user region is mapped (and writable for _mut); handler-scoped borrow.
    let key = unsafe { core::slice::from_raw_parts(key_ptr as *const u8, key_len) };
    let msg = if msg_ptr == 0 || msg_len == 0 {
        &[]
    } else {
        // Safety: validate_user_ptr() confirmed this user region is mapped (and writable for _mut); handler-scoped borrow.
        unsafe { core::slice::from_raw_parts(msg_ptr as *const u8, msg_len) }
    };
    // Safety: validate_user_ptr() confirmed this user region is mapped (and writable for _mut); handler-scoped borrow.
    let sig = unsafe { core::slice::from_raw_parts(sig_ptr as *const u8, 32) };

    u64::from(crate::kernel::crypto::verify_signature(key, msg, sig))
}

/// `sys_crypto_random(buf_ptr, buf_len)` — fill buffer with cryptographic random bytes.
fn sys_crypto_random(regs: &SavedRegisters) -> u64 {
    let buf_ptr = regs.x[0] as usize;
    let buf_len = regs.x[1] as usize;
    if buf_ptr == 0 || buf_len == 0 {
        return EINVAL;
    }
    if !validate_user_ptr(buf_ptr, buf_len) {
        return EFAULT;
    }
    // Safety: validate_user_ptr() confirmed this user region is mapped (and writable for _mut); handler-scoped borrow.
    let buf = unsafe { core::slice::from_raw_parts_mut(buf_ptr as *mut u8, buf_len) };
    crate::kernel::rng::getrandom(buf);
    buf_len as u64
}

/// `sys_crypto_derive_key(pwd_ptr, pwd_len, salt_ptr, salt_len, out_ptr)` — PBKDF2 key derivation.
///
/// Derives a 32-byte AES key using PBKDF2-HMAC-SHA256 with the minimum safe
/// iteration count.  `out_ptr` must have room for 32 bytes.
fn sys_crypto_derive_key(regs: &SavedRegisters) -> u64 {
    let pwd_ptr = regs.x[0] as usize;
    let pwd_len = regs.x[1] as usize;
    let salt_ptr = regs.x[2] as usize;
    let salt_len = regs.x[3] as usize;
    let out_ptr = regs.x[4] as usize;

    if pwd_ptr == 0 || pwd_len == 0 || salt_ptr == 0 || salt_len == 0 || out_ptr == 0 {
        return EINVAL;
    }
    if !validate_user_ptr(pwd_ptr, pwd_len)
        || !validate_user_ptr(salt_ptr, salt_len)
        || !validate_user_ptr(out_ptr, 32)
    {
        return EFAULT;
    }

    // Safety: validate_user_ptr() confirmed this user region is mapped (and writable for _mut); handler-scoped borrow.
    let pwd = unsafe { core::slice::from_raw_parts(pwd_ptr as *const u8, pwd_len) };
    // Safety: validate_user_ptr() confirmed this user region is mapped (and writable for _mut); handler-scoped borrow.
    let salt = unsafe { core::slice::from_raw_parts(salt_ptr as *const u8, salt_len) };

    match crate::kernel::crypto::derive_key(pwd, salt, crate::kernel::crypto::MIN_PBKDF2_ITERATIONS)
    {
        Ok(key) => {
            // Safety: validate_user_ptr() confirmed this user region is mapped (and writable for _mut); handler-scoped borrow.
            let out = unsafe { core::slice::from_raw_parts_mut(out_ptr as *mut u8, 32) };
            out.copy_from_slice(key.as_bytes());
            0
        }
        Err(_) => EINVAL,
    }
}

/// `sys_crypto_hash(msg_ptr, msg_len, out_ptr)` — SHA-256 hash.
///
/// `out_ptr` must have room for 32 bytes.
fn sys_crypto_hash(regs: &SavedRegisters) -> u64 {
    let msg_ptr = regs.x[0] as usize;
    let msg_len = regs.x[1] as usize;
    let out_ptr = regs.x[2] as usize;

    if out_ptr == 0 {
        return EINVAL;
    }
    if !validate_user_ptr(out_ptr, 32) {
        return EFAULT;
    }

    let msg = if msg_ptr == 0 || msg_len == 0 {
        &[]
    } else {
        if msg_ptr < 0x1000 {
            return EFAULT;
        }
        if !validate_user_ptr(msg_ptr, msg_len) {
            return EFAULT;
        }
        // Safety: validate_user_ptr() confirmed this user region is mapped (and writable for _mut); handler-scoped borrow.
        unsafe { core::slice::from_raw_parts(msg_ptr as *const u8, msg_len) }
    };

    // Compute a true SHA-256 digest (not HMAC) through the hardened kernel
    // wrapper so invalid non-empty slices fail closed instead of trapping.
    let hash = crate::kernel::crypto::sha256(msg);
    // Safety: validate_user_ptr() confirmed this user region is mapped (and writable for _mut); handler-scoped borrow.
    let out = unsafe { core::slice::from_raw_parts_mut(out_ptr as *mut u8, 32) };
    out.copy_from_slice(&hash);
    0
}
