//! Sandboxed WebAssembly apps — wasmi runtime glue (feature `wasm-apps`).
//!
//! Frameworks: UCF SBX-001, SOC 2 CC8.1, ISO 27001 A.8.32, IEC 81001-5-1 §5.4.4.
//!
//! Operators build ordinary `std` Rust for `wasm32-wasip1` on the host with
//! the pinned rustc and copy the `.wasm` to `/opt/nxapps/`; `app run` executes
//! it here in the wasmi interpreter.  Interpretation (no JIT) keeps W^X intact
//! and the guest inside a memory-safe VM: a guest bug ends the guest, never
//! the kernel.  Spec: docs/superpowers/specs/2026-11-04-wasm-rust-apps-design.md.
//!
//! Confinement, in the order it applies:
//! - module size cap before parsing; wasmi validates the module;
//! - imports: only `wasi_snapshot_preview1`.  Every WASI call we implement is
//!   linked; every other WASI call the module declares gets an `ENOSYS` stub
//!   of its declared type (so a module that merely references one still
//!   loads); any import from another module refuses the load;
//! - linear memory capped (`RunOptions::mem_limit`), one instance/memory;
//! - fuel: the guest runs in `FUEL_SLICE` resumable slices.  Between slices
//!   we pet the watchdog, poll Ctrl-C and check the wall clock, so a guest
//!   `loop {}` can neither freeze the cooperative console nor trip the
//!   hardware watchdog;
//! - every guest pointer/length goes through `wasi_shim` bounds checks.
//!
//! All the pure decisions live in `wasi_shim.rs` (host-tested); this file is
//! the part that needs wasmi and the kernel.

use alloc::string::String;
use alloc::vec::Vec;

use wasmi::{
    Caller, Config, Engine, Error, Extern, ExternType, Linker, Memory, Module, ResumableCall,
    Store, StoreLimits, StoreLimitsBuilder, Val, ValType,
};

use crate::kernel::sandbox::capability::{
    self as sandbox_caps, Capability, CapabilitySet, ScriptId, NO_SCRIPT,
};
use crate::kernel::wasi_shim::{
    self, FsErrorKind, ERRNO_ACCES, ERRNO_BADF, ERRNO_EXIST, ERRNO_FAULT, ERRNO_INVAL, ERRNO_IO,
    ERRNO_ISDIR, ERRNO_NOSPC, ERRNO_NOSYS, ERRNO_NOTCAPABLE, ERRNO_NOTDIR, ERRNO_SUCCESS,
    FILETYPE_CHARACTER_DEVICE, FILETYPE_DIRECTORY, FILETYPE_REGULAR_FILE, PREOPEN_FD,
};

const WASI: &str = "wasi_snapshot_preview1";
/// fd_seek on a character device.
const ERRNO_SPIPE: u16 = 70;
/// One fd_read never pulls more than this from the console.
const STDIN_CHUNK: usize = 4096;
/// Apps live here as `<name>.wasm` (+ optional signed `<name>.nsmf`).
pub const APP_DIR: &str = "/opt/nxapps";

/// The WASI preview-1 calls this runtime implements (also what `app info`
/// reports as "implemented").  Everything else declared by a module from
/// `wasi_snapshot_preview1` is linked as an ENOSYS stub.
const IMPLEMENTED: &[&str] = &[
    "fd_write",
    "fd_read",
    "args_sizes_get",
    "args_get",
    "environ_sizes_get",
    "environ_get",
    "clock_time_get",
    "clock_res_get",
    "random_get",
    "proc_exit",
    "sched_yield",
    "fd_fdstat_get",
    "fd_prestat_get",
    "fd_prestat_dir_name",
    "fd_close",
    "fd_seek",
    "fd_tell",
    "fd_filestat_get",
    "fd_readdir",
    "path_open",
    "path_filestat_get",
    "path_create_directory",
    "path_unlink_file",
    "path_remove_directory",
    "path_rename",
];

/// First guest file descriptor after stdio (0..=2) and the preopen (3).
const FIRST_FILE_FD: u32 = PREOPEN_FD + 1;
/// Open files per run; a guest leaking descriptors hits EMFILE-like EIO.
const MAX_OPEN_FILES: usize = 32;
/// Whole-file model: a file is read into memory on open and written back on
/// close / app exit.  Cap per open file so a guest cannot pull an arbitrarily
/// large EFS2 file into the kernel heap.
const MAX_FILE_BYTES: usize = 16 << 20;

#[derive(Clone, Copy, Debug)]
pub struct RunOptions {
    pub time_limit_s: u32,
    pub mem_limit: usize,
}

impl Default for RunOptions {
    fn default() -> Self {
        Self {
            time_limit_s: wasi_shim::DEFAULT_TIME_LIMIT_S,
            mem_limit: wasi_shim::DEFAULT_MEM_LIMIT,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Exited(u32),
    Trapped(&'static str),
    Interrupted,
    TimedOut,
    LoadFailed(&'static str),
    /// The app has a manifest that failed (signature, trust anchor, replay,
    /// id range, or the module no longer matches it).  Fail closed: the app
    /// never runs with "no capabilities" instead.
    Refused(&'static str),
}

#[derive(Clone, Copy, Debug)]
pub struct RunReport {
    pub outcome: Outcome,
    pub fuel_used: u64,
    pub peak_mem: usize,
    pub module_sha256: [u8; 32],
    /// File write-backs (close / app exit) that failed — the guest may have
    /// seen success for writes that never reached EFS2 (final review I2).
    pub write_failures: u32,
}

/// Why a console line read ended without a line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadStop {
    Cancelled,
    TimedOut,
}

/// The console the guest talks to.  cli.rs implements it over the UART so
/// this module never depends on the CLI.
pub trait Console {
    /// Guest stdout (fd 1) / stderr (fd 2).
    fn write(&mut self, fd: u32, bytes: &[u8]);
    /// One line (including its terminator) into `buf`; blocks until a line,
    /// Ctrl-C, or `deadline_ms` (wallclock::monotonic_ms) passes.
    fn read_line(&mut self, buf: &mut [u8], deadline_ms: u64) -> Result<usize, ReadStop>;
    /// Non-blocking Ctrl-C poll between fuel slices.
    fn cancel_requested(&mut self) -> bool;
}

/// Why the guest stopped, recorded by host functions before they return an
/// error — read back after the call so the outcome never depends on how
/// wasmi wraps a host error.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Stop {
    Exit(u32),
    Interrupted,
    TimedOut,
}

struct Host {
    name: String,
    argv: Vec<String>,
    caps: CapabilitySet,
    script: ScriptId,
    limits: StoreLimits,
    deadline_ms: u64,
    stop: Option<Stop>,
    /// Guest fds `FIRST_FILE_FD..`; `None` = closed slot.
    files: Vec<Option<OpenFile>>,
    /// One shared buffer per open path (final review I2: per-fd copies lost
    /// writes when two fds named one file); indexed by `OpenFile::File::buf`.
    bufs: Vec<Option<FileBuf>>,
    /// Bytes held by `bufs`, charged against `wasi_shim::RUN_FILE_BUDGET`.
    file_bytes: usize,
    write_failures: u32,
    /// Last watchdog pet / Ctrl-C poll from inside a host call.
    last_tick_ms: u64,
    /// Imports already reported as capability-denied in this run (one log
    /// event per (run, import) — Task 4 / spec "Audit").
    denied: Vec<&'static str>,
    /// Lifetime-erased `&mut dyn Console` borrowed for exactly the duration
    /// of `run` (see the SAFETY note there).  Never dereferenced after
    /// `run` returns: the Store that owns this Host is dropped first.
    console: *mut (dyn Console + 'static),
}

enum OpenFile {
    File {
        buf: usize,
        pos: usize,
        mode: OpenMode,
    },
    Dir {
        path: String,
    },
}

#[derive(Clone, Copy)]
struct OpenMode {
    readable: bool,
    writable: bool,
    append: bool,
}

/// Whole-file model: read on first open, written back on close / app exit.
struct FileBuf {
    path: String,
    data: Vec<u8>,
    dirty: bool,
    refs: u32,
}

/// How often a host call pets the watchdog and polls Ctrl-C (final review
/// C1: a guest making many cheap I/O calls inside one fuel slice must not
/// starve either — slice boundaries alone came too rarely).
const TICK_MS: u64 = 10;

fn fs_kind(e: crate::kernel::fs::FsError) -> FsErrorKind {
    use crate::kernel::fs::FsError;
    match e {
        FsError::NotFound => FsErrorKind::NotFound,
        FsError::AlreadyExists => FsErrorKind::AlreadyExists,
        FsError::NotDirectory => FsErrorKind::NotDirectory,
        FsError::NotFile => FsErrorKind::NotFile,
        FsError::NotEmpty => FsErrorKind::NotEmpty,
        FsError::NameTooLong => FsErrorKind::NameTooLong,
        _ => FsErrorKind::Other,
    }
}

fn fs_err(e: crate::kernel::fs::FsError) -> u16 {
    wasi_shim::fs_errno(fs_kind(e))
}

impl Host {
    /// Capability gate (SBX-001): the run's script must hold `cap`.  An
    /// unsigned app runs as NO_SCRIPT, which holds nothing.
    fn gate(&mut self, cap: Capability, import: &'static str) -> Result<(), u16> {
        // Both must agree: the grant the caller resolved for this run AND the
        // live registry slot for the run's script id (defence in depth — a
        // revoked slot ends the grant even mid-run).
        if self.caps.contains(cap) && sandbox_caps::check_for_script(self.script, cap) {
            return Ok(());
        }
        if !self.denied.contains(&import) {
            self.denied.push(import);
            note_denied(&self.name, import);
        }
        Err(ERRNO_NOTCAPABLE)
    }

    /// Capability + operator FS ACL, the same two gates every other
    /// operator-reachable write path passes (fs_acl.rs, 2026-10-20).
    fn gate_path(&mut self, write: bool, path: &str, import: &'static str) -> Result<(), u16> {
        self.gate(
            if write {
                Capability::FsWrite
            } else {
                Capability::FsRead
            },
            import,
        )?;
        let ok = if write {
            crate::kernel::fs_acl::write_allowed(path)
        } else {
            crate::kernel::fs_acl::read_allowed(path)
        };
        if ok {
            Ok(())
        } else {
            Err(ERRNO_ACCES)
        }
    }

    fn resolve(&self, mem: &[u8], dirfd: i32, ptr: i32, len: i32) -> Result<String, u16> {
        let guest = wasi_shim::guest_str(mem, ptr as u32, len as u32)?;
        wasi_shim::resolve_guest_path(&self.name, dirfd as u32, guest)
    }

    /// `/sandbox/<app>` exists before the first write (kernel-internal).
    fn ensure_app_dir(&self) -> Result<(), u16> {
        let mut root = String::from("/sandbox/");
        root.push_str(&self.name);
        match crate::kernel::fs::resolve_path(&root) {
            Ok(Some(_)) => Ok(()),
            _ => crate::kernel::fs::create_dir_path(&root)
                .map(|_| ())
                .map_err(fs_err),
        }
    }

    fn file(&mut self, fd: i32) -> Result<&mut OpenFile, u16> {
        let idx = (fd as u32).checked_sub(FIRST_FILE_FD).ok_or(ERRNO_BADF)? as usize;
        self.files
            .get_mut(idx)
            .and_then(Option::as_mut)
            .ok_or(ERRNO_BADF)
    }

    /// (shared buffer, this fd's position, its mode, the run's byte budget).
    fn file_parts(
        &mut self,
        fd: i32,
    ) -> Result<(&mut FileBuf, &mut usize, OpenMode, &mut usize), u16> {
        let idx = (fd as u32).checked_sub(FIRST_FILE_FD).ok_or(ERRNO_BADF)? as usize;
        let Some(Some(OpenFile::File { buf, pos, mode })) = self.files.get_mut(idx) else {
            return Err(ERRNO_BADF);
        };
        let b = self
            .bufs
            .get_mut(*buf)
            .and_then(Option::as_mut)
            .ok_or(ERRNO_BADF)?;
        Ok((b, pos, *mode, &mut self.file_bytes))
    }

    fn add_file(&mut self, f: OpenFile) -> Result<u32, u16> {
        let idx = match self.files.iter().position(Option::is_none) {
            Some(i) => i,
            None if self.files.len() < MAX_OPEN_FILES => {
                self.files.push(None);
                self.files.len() - 1
            }
            None => return Err(ERRNO_IO),
        };
        self.files[idx] = Some(f);
        Ok(FIRST_FILE_FD + idx as u32)
    }

    fn find_buf(&self, path: &str) -> Option<usize> {
        self.bufs
            .iter()
            .position(|b| b.as_ref().is_some_and(|b| b.path == path))
    }

    /// A new buffer for `path`; `load = Some(size)` reads the file in.  The
    /// bytes are charged to the run budget and allocated fallibly — a guest
    /// can never make a kernel allocation fail (panic = abort).
    fn new_buf(&mut self, path: String, load: Option<u64>) -> Result<usize, u16> {
        let mut data = Vec::new();
        if let Some(size) = load {
            let size = usize::try_from(size).map_err(|_| ERRNO_NOSPC)?;
            if size > MAX_FILE_BYTES {
                return Err(ERRNO_NOSPC);
            }
            let used = wasi_shim::budget_take(self.file_bytes, size, wasi_shim::RUN_FILE_BUDGET)?;
            data.try_reserve_exact(size).map_err(|_| ERRNO_NOSPC)?;
            data.resize(size, 0);
            let got = crate::kernel::fs::read_file_path(&path, &mut data).map_err(fs_err)?;
            data.truncate(got);
            self.file_bytes = used - (size - got);
        }
        let b = FileBuf {
            path,
            data,
            dirty: false,
            refs: 1,
        };
        match self.bufs.iter().position(Option::is_none) {
            Some(i) => {
                self.bufs[i] = Some(b);
                Ok(i)
            }
            None => {
                self.bufs.push(Some(b));
                Ok(self.bufs.len() - 1)
            }
        }
    }

    /// Write a dirty buffer back.  A failure is counted (and reported in the
    /// run's end line and log event) because the guest's writes "succeeded".
    fn flush_buf(&mut self, i: usize) -> Result<(), u16> {
        let Some(Some(b)) = self.bufs.get_mut(i) else {
            return Ok(());
        };
        if !b.dirty {
            return Ok(());
        }
        match crate::kernel::fs::upsert_file_path(&b.path, &b.data) {
            Ok(_) => {
                b.dirty = false;
                Ok(())
            }
            Err(e) => {
                b.dirty = false;
                self.write_failures += 1;
                Err(fs_err(e))
            }
        }
    }

    fn release_buf(&mut self, i: usize) {
        if let Some(Some(b)) = self.bufs.get_mut(i) {
            b.refs -= 1;
            if b.refs == 0 {
                self.file_bytes -= b.data.len();
                self.bufs[i] = None;
            }
        }
    }

    fn close(&mut self, fd: i32) -> Result<(), u16> {
        let idx = (fd as u32).checked_sub(FIRST_FILE_FD).ok_or(ERRNO_BADF)? as usize;
        let f = self
            .files
            .get_mut(idx)
            .and_then(Option::take)
            .ok_or(ERRNO_BADF)?;
        if let OpenFile::File { buf, .. } = f {
            let r = self.flush_buf(buf);
            self.release_buf(buf);
            return r;
        }
        Ok(())
    }

    /// Writes not yet closed still reach EFS2 when the guest exits/traps —
    /// `std::process::exit` after a write must not lose it.  Failures are
    /// counted in `write_failures`.
    fn flush_all(&mut self) {
        for i in 0..self.bufs.len() {
            let _ = self.flush_buf(i);
        }
        self.files.clear();
        self.bufs.clear();
        self.file_bytes = 0;
    }

    /// Called from inside I/O host calls: the deadline always, the watchdog
    /// and Ctrl-C every `TICK_MS`.
    fn tick(&mut self) -> Option<Stop> {
        let now = now_ms();
        if now >= self.deadline_ms {
            return Some(Stop::TimedOut);
        }
        if now.saturating_sub(self.last_tick_ms) >= TICK_MS {
            self.last_tick_ms = now;
            crate::drivers::wdt::pet();
            if self.console().cancel_requested() {
                return Some(Stop::Interrupted);
            }
        }
        None
    }

    fn console(&mut self) -> &mut dyn Console {
        // SAFETY: `console` points at the `&mut dyn Console` passed to `run`,
        // which outlives the Store (and so every host call); host calls are
        // sequential on the console core, so no aliasing &mut exists.
        unsafe { &mut *self.console }
    }
}

fn now_ms() -> u64 {
    crate::kernel::wallclock::monotonic_ms()
}

fn errno(e: u16) -> i32 {
    i32::from(e)
}

fn memory(caller: &Caller<'_, Host>) -> Option<Memory> {
    caller.get_export("memory").and_then(Extern::into_memory)
}

/// Run `f` over (guest memory, host state).  A module without an exported
/// `memory` gets EFAULT for any pointer-taking call.
fn with_mem<R>(
    caller: &mut Caller<'_, Host>,
    f: impl FnOnce(&mut [u8], &mut Host) -> Result<R, u16>,
) -> Result<R, u16> {
    let mem = memory(caller).ok_or(ERRNO_FAULT)?;
    let (data, host) = mem.data_and_store_mut(caller);
    f(data, host)
}

fn put_u32(mem: &mut [u8], ptr: i32, v: u32) -> Result<(), u16> {
    let r = wasi_shim::checked_range(mem.len(), ptr as u32, 4)?;
    mem[r].copy_from_slice(&v.to_le_bytes());
    Ok(())
}

fn put_u64(mem: &mut [u8], ptr: i32, v: u64) -> Result<(), u16> {
    let r = wasi_shim::checked_range(mem.len(), ptr as u32, 8)?;
    mem[r].copy_from_slice(&v.to_le_bytes());
    Ok(())
}

fn status(r: Result<(), u16>) -> i32 {
    errno(r.err().unwrap_or(ERRNO_SUCCESS))
}

/// After an I/O host call: stop the guest if Ctrl-C or the deadline arrived
/// meanwhile, else return its errno.
fn io_tick(c: &mut Caller<'_, Host>, rc: i32) -> Result<i32, Error> {
    if let Some(stop) = c.data_mut().tick() {
        c.data_mut().stop = Some(stop);
        return Err(Error::new("app stopped during I/O"));
    }
    Ok(rc)
}

fn define_wasi(linker: &mut Linker<Host>) -> Result<(), wasmi::errors::LinkerError> {
    linker.func_wrap(
        WASI,
        "fd_write",
        |mut c: Caller<'_, Host>, fd: i32, iovs: i32, n: i32, out: i32| -> Result<i32, Error> {
            let r = with_mem(&mut c, |mem, host| {
                let all = wasi_shim::parse_iovecs(mem, iovs as u32, n as u32)?;
                // At most WRITE_CHUNK per call (short write): never one
                // allocation sized by the guest (final review C1).
                let iovs = wasi_shim::bounded_iovecs(&all, wasi_shim::WRITE_CHUNK);
                let bytes = wasi_shim::gather(mem, &iovs)?;
                match fd {
                    1 | 2 => host.console().write(fd as u32, &bytes),
                    _ => {
                        let (b, pos, mode, used) = host.file_parts(fd)?;
                        if !mode.writable {
                            return Err(ERRNO_BADF);
                        }
                        if mode.append {
                            *pos = b.data.len();
                        }
                        let end = pos.checked_add(bytes.len()).ok_or(ERRNO_NOSPC)?;
                        if end > MAX_FILE_BYTES {
                            return Err(ERRNO_NOSPC);
                        }
                        if end > b.data.len() {
                            let grow = end - b.data.len();
                            let total =
                                wasi_shim::budget_take(*used, grow, wasi_shim::RUN_FILE_BUDGET)?;
                            b.data.try_reserve(grow).map_err(|_| ERRNO_NOSPC)?;
                            b.data.resize(end, 0);
                            *used = total;
                        }
                        b.data[*pos..end].copy_from_slice(&bytes);
                        *pos = end;
                        b.dirty = true;
                    }
                }
                put_u32(mem, out, bytes.len() as u32)
            });
            io_tick(&mut c, status(r))
        },
    )?;
    linker.func_wrap(
        WASI,
        "fd_read",
        |mut c: Caller<'_, Host>, fd: i32, iovs: i32, n: i32, out: i32| -> Result<i32, Error> {
            if fd as u32 >= FIRST_FILE_FD {
                let r = with_mem(&mut c, |mem, host| {
                    let all = wasi_shim::parse_iovecs(mem, iovs as u32, n as u32)?;
                    let iovs = wasi_shim::bounded_iovecs(&all, wasi_shim::WRITE_CHUNK);
                    let (b, pos, mode, _) = host.file_parts(fd)?;
                    if !mode.readable {
                        return Err(ERRNO_BADF);
                    }
                    let start = (*pos).min(b.data.len());
                    let wrote = wasi_shim::scatter(mem, &iovs, &b.data[start..])?;
                    *pos = start + wrote;
                    put_u32(mem, out, wrote as u32)
                });
                return io_tick(&mut c, status(r));
            }
            if fd != 0 {
                return Ok(errno(if fd == PREOPEN_FD as i32 {
                    ERRNO_ISDIR
                } else {
                    ERRNO_BADF
                }));
            }
            let mut stop = None;
            let r = with_mem(&mut c, |mem, host| {
                let iovs = wasi_shim::parse_iovecs(mem, iovs as u32, n as u32)?;
                let want: usize = iovs
                    .iter()
                    .map(|v| v.len as usize)
                    .sum::<usize>()
                    .min(STDIN_CHUNK);
                let mut line = alloc::vec![0u8; want];
                let deadline = host.deadline_ms;
                match host.console().read_line(&mut line, deadline) {
                    Ok(got) => {
                        let wrote = wasi_shim::scatter(mem, &iovs, &line[..got])?;
                        put_u32(mem, out, wrote as u32)
                    }
                    Err(ReadStop::Cancelled) => {
                        stop = Some(Stop::Interrupted);
                        Ok(())
                    }
                    Err(ReadStop::TimedOut) => {
                        stop = Some(Stop::TimedOut);
                        Ok(())
                    }
                }
            });
            if let Some(s) = stop {
                c.data_mut().stop = Some(s);
                return Err(Error::new("console read ended"));
            }
            Ok(status(r))
        },
    )?;
    linker.func_wrap(
        WASI,
        "args_sizes_get",
        |mut c: Caller<'_, Host>, argc: i32, size: i32| -> i32 {
            status(with_mem(&mut c, |mem, host| {
                let items: Vec<&str> = host.argv.iter().map(String::as_str).collect();
                let (n, bytes) = wasi_shim::strings_sizes(&items);
                put_u32(mem, argc, n)?;
                put_u32(mem, size, bytes)
            }))
        },
    )?;
    linker.func_wrap(
        WASI,
        "args_get",
        |mut c: Caller<'_, Host>, ptrs: i32, buf: i32| -> i32 {
            status(with_mem(&mut c, |mem, host| {
                let items: Vec<&str> = host.argv.iter().map(String::as_str).collect();
                wasi_shim::write_strings(mem, ptrs as u32, buf as u32, &items)
            }))
        },
    )?;
    // The environment is deliberately empty: nothing about the device leaks
    // to a guest through env vars.
    linker.func_wrap(
        WASI,
        "environ_sizes_get",
        |mut c: Caller<'_, Host>, n: i32, size: i32| -> i32 {
            status(with_mem(&mut c, |mem, _| {
                put_u32(mem, n, 0)?;
                put_u32(mem, size, 0)
            }))
        },
    )?;
    linker.func_wrap(
        WASI,
        "environ_get",
        |_c: Caller<'_, Host>, _p: i32, _b: i32| -> i32 { errno(ERRNO_SUCCESS) },
    )?;
    linker.func_wrap(
        WASI,
        "clock_time_get",
        |mut c: Caller<'_, Host>, id: i32, _precision: i64, out: i32| -> i32 {
            status(with_mem(&mut c, |mem, _| {
                let ns = wasi_shim::clock_ns(
                    id as u32,
                    now_ms(),
                    crate::kernel::wallclock::now_unix_ms(),
                )?;
                put_u64(mem, out, ns)
            }))
        },
    )?;
    linker.func_wrap(
        WASI,
        "clock_res_get",
        |mut c: Caller<'_, Host>, id: i32, out: i32| -> i32 {
            status(with_mem(&mut c, |mem, _| {
                if id as u32 > 3 {
                    return Err(ERRNO_INVAL);
                }
                put_u64(mem, out, 1_000_000)
            }))
        },
    )?;
    linker.func_wrap(
        WASI,
        "random_get",
        |mut c: Caller<'_, Host>, buf: i32, len: i32| -> i32 {
            status(with_mem(&mut c, |mem, _| {
                let r = wasi_shim::checked_range(mem.len(), buf as u32, len as u32)?;
                crate::kernel::rng::try_getrandom(&mut mem[r]).map_err(|_| ERRNO_IO)
            }))
        },
    )?;
    linker.func_wrap(
        WASI,
        "proc_exit",
        |mut c: Caller<'_, Host>, code: i32| -> Result<(), Error> {
            c.data_mut().stop = Some(Stop::Exit(code as u32));
            Err(Error::i32_exit(code))
        },
    )?;
    linker.func_wrap(WASI, "sched_yield", |_c: Caller<'_, Host>| -> i32 {
        errno(ERRNO_SUCCESS)
    })?;
    linker.func_wrap(
        WASI,
        "fd_fdstat_get",
        |mut c: Caller<'_, Host>, fd: i32, out: i32| -> i32 {
            // fdstat: filetype u8 @0, flags u16 @2, rights_base u64 @8,
            // rights_inheriting u64 @16 (24 bytes).
            status(with_mem(&mut c, |mem, host| {
                let filetype = match fd {
                    0..=2 => FILETYPE_CHARACTER_DEVICE,
                    3 => FILETYPE_DIRECTORY,
                    _ => match host.file(fd)? {
                        OpenFile::File { .. } => FILETYPE_REGULAR_FILE,
                        OpenFile::Dir { .. } => FILETYPE_DIRECTORY,
                    },
                };
                let r = wasi_shim::checked_range(mem.len(), out as u32, 24)?;
                let s = &mut mem[r];
                s.fill(0);
                s[0] = filetype;
                s[8..16].copy_from_slice(&u64::MAX.to_le_bytes());
                s[16..24].copy_from_slice(&u64::MAX.to_le_bytes());
                Ok(())
            }))
        },
    )?;
    linker.func_wrap(
        WASI,
        "fd_prestat_get",
        |mut c: Caller<'_, Host>, fd: i32, out: i32| -> i32 {
            if fd as u32 != PREOPEN_FD {
                return errno(ERRNO_BADF);
            }
            // prestat: tag u8 @0 (0 = dir), name_len u32 @4.  Name is "/".
            status(with_mem(&mut c, |mem, _| {
                let r = wasi_shim::checked_range(mem.len(), out as u32, 8)?;
                mem[r.clone()].fill(0);
                put_u32(mem, out + 4, 1)
            }))
        },
    )?;
    linker.func_wrap(
        WASI,
        "fd_prestat_dir_name",
        |mut c: Caller<'_, Host>, fd: i32, buf: i32, len: i32| -> i32 {
            if fd as u32 != PREOPEN_FD {
                return errno(ERRNO_BADF);
            }
            status(with_mem(&mut c, |mem, _| {
                if len < 1 {
                    return Err(ERRNO_INVAL);
                }
                let r = wasi_shim::checked_range(mem.len(), buf as u32, 1)?;
                mem[r.start] = b'/';
                Ok(())
            }))
        },
    )?;
    linker.func_wrap(
        WASI,
        "fd_close",
        |mut c: Caller<'_, Host>, fd: i32| -> i32 {
            if (0..=PREOPEN_FD as i32).contains(&fd) {
                return errno(ERRNO_SUCCESS);
            }
            status(c.data_mut().close(fd))
        },
    )?;
    linker.func_wrap(
        WASI,
        "fd_seek",
        |mut c: Caller<'_, Host>, fd: i32, off: i64, whence: i32, out: i32| -> i32 {
            if (0..=2).contains(&fd) {
                return errno(ERRNO_SPIPE);
            }
            status(with_mem(&mut c, |mem, host| {
                let (b, pos, _, _) = host.file_parts(fd)?;
                let base: i64 = match whence {
                    0 => 0,
                    1 => *pos as i64,
                    2 => b.data.len() as i64,
                    _ => return Err(ERRNO_INVAL),
                };
                let new = base
                    .checked_add(off)
                    .filter(|p| *p >= 0)
                    .ok_or(ERRNO_INVAL)?;
                *pos = new as usize;
                put_u64(mem, out, new as u64)
            }))
        },
    )?;
    linker.func_wrap(
        WASI,
        "fd_tell",
        |mut c: Caller<'_, Host>, fd: i32, out: i32| -> i32 {
            status(with_mem(&mut c, |mem, host| {
                let (_, pos, _, _) = host.file_parts(fd)?;
                let p = *pos as u64;
                put_u64(mem, out, p)
            }))
        },
    )?;
    linker.func_wrap(
        WASI,
        "fd_filestat_get",
        |mut c: Caller<'_, Host>, fd: i32, out: i32| -> i32 {
            status(with_mem(&mut c, |mem, host| {
                let st = match fd {
                    0..=2 => wasi_shim::encode_filestat(FILETYPE_CHARACTER_DEVICE, 0),
                    3 => wasi_shim::encode_filestat(FILETYPE_DIRECTORY, 0),
                    _ => match host.file(fd)? {
                        OpenFile::Dir { .. } => wasi_shim::encode_filestat(FILETYPE_DIRECTORY, 0),
                        OpenFile::File { .. } => {
                            let (b, _, _, _) = host.file_parts(fd)?;
                            wasi_shim::encode_filestat(FILETYPE_REGULAR_FILE, b.data.len() as u64)
                        }
                    },
                };
                let r = wasi_shim::checked_range(mem.len(), out as u32, 64)?;
                mem[r].copy_from_slice(&st);
                Ok(())
            }))
        },
    )?;
    define_wasi_paths(linker)
}

/// The capability-gated file imports (UCF SBX-001).  Every path resolves
/// inside `/sandbox/<app>/` (wasi_shim::resolve_guest_path), then passes the
/// FsRead/FsWrite capability gate and the operator FS ACL.
fn define_wasi_paths(linker: &mut Linker<Host>) -> Result<(), wasmi::errors::LinkerError> {
    use crate::kernel::fs;
    linker.func_wrap(
        WASI,
        "path_open",
        |mut c: Caller<'_, Host>,
         dirfd: i32,
         _dirflags: i32,
         p: i32,
         pl: i32,
         oflags: i32,
         rights: i64,
         _rights_inh: i64,
         fdflags: i32,
         out: i32|
         -> i32 {
            status(with_mem(&mut c, |mem, host| {
                let path = host.resolve(mem, dirfd, p, pl)?;
                let want = wasi_shim::open_intent(oflags as u16, rights as u64, fdflags as u16);
                if want.read {
                    host.gate_path(false, &path, "path_open")?;
                }
                if want.write {
                    host.gate_path(true, &path, "path_open")?;
                }
                let mode = OpenMode {
                    readable: want.read,
                    writable: want.write,
                    append: want.append,
                };
                let f = match (host.find_buf(&path), fs::stat_path(&path)) {
                    (_, Ok((fs::NodeType::Directory, _))) => {
                        if want.write {
                            return Err(ERRNO_ISDIR);
                        }
                        OpenFile::Dir { path }
                    }
                    // Already open in this run: share its buffer (I2).
                    (Some(i), _) => {
                        if want.directory {
                            return Err(ERRNO_NOTDIR);
                        }
                        if want.create && want.excl {
                            return Err(ERRNO_EXIST);
                        }
                        let b = host.bufs[i].as_mut().ok_or(ERRNO_BADF)?;
                        if want.trunc {
                            host.file_bytes -= b.data.len();
                            b.data.clear();
                            b.dirty = true;
                        }
                        b.refs += 1;
                        OpenFile::File {
                            buf: i,
                            pos: 0,
                            mode,
                        }
                    }
                    (None, Ok((_, size))) => {
                        if want.directory {
                            return Err(ERRNO_NOTDIR);
                        }
                        if want.create && want.excl {
                            return Err(ERRNO_EXIST);
                        }
                        let i = host.new_buf(path, if want.trunc { None } else { Some(size) })?;
                        if want.trunc {
                            host.bufs[i].as_mut().ok_or(ERRNO_BADF)?.dirty = true;
                        }
                        OpenFile::File {
                            buf: i,
                            pos: 0,
                            mode,
                        }
                    }
                    (None, Err(fs::FsError::NotFound)) if want.create && !want.directory => {
                        // Create it NOW, so a missing parent, a full volume or
                        // a rejected name fails the open the guest checks —
                        // not a close whose error std's File::drop discards (I2).
                        let parent = path.rsplit_once('/').map_or("", |(p, _)| p);
                        let mut root = String::from("/sandbox/");
                        root.push_str(&host.name);
                        if parent == root {
                            host.ensure_app_dir()?;
                        } else {
                            match fs::stat_path(parent) {
                                Ok((fs::NodeType::Directory, _)) => {}
                                Ok(_) => return Err(ERRNO_NOTDIR),
                                Err(e) => return Err(fs_err(e)),
                            }
                        }
                        fs::upsert_file_path(&path, &[]).map_err(fs_err)?;
                        let i = host.new_buf(path, None)?;
                        OpenFile::File {
                            buf: i,
                            pos: 0,
                            mode,
                        }
                    }
                    (None, Err(e)) => return Err(fs_err(e)),
                };
                let fd = host.add_file(f)?;
                put_u32(mem, out, fd)
            }))
        },
    )?;
    linker.func_wrap(
        WASI,
        "path_filestat_get",
        |mut c: Caller<'_, Host>, dirfd: i32, _flags: i32, p: i32, pl: i32, out: i32| -> i32 {
            status(with_mem(&mut c, |mem, host| {
                let path = host.resolve(mem, dirfd, p, pl)?;
                host.gate_path(false, &path, "path_filestat_get")?;
                let st = match fs::stat_path(&path).map_err(fs_err)? {
                    (fs::NodeType::Directory, _) => {
                        wasi_shim::encode_filestat(FILETYPE_DIRECTORY, 0)
                    }
                    (_, size) => wasi_shim::encode_filestat(FILETYPE_REGULAR_FILE, size),
                };
                let r = wasi_shim::checked_range(mem.len(), out as u32, 64)?;
                mem[r].copy_from_slice(&st);
                Ok(())
            }))
        },
    )?;
    linker.func_wrap(
        WASI,
        "path_create_directory",
        |mut c: Caller<'_, Host>, dirfd: i32, p: i32, pl: i32| -> i32 {
            status(with_mem(&mut c, |mem, host| {
                let path = host.resolve(mem, dirfd, p, pl)?;
                host.gate_path(true, &path, "path_create_directory")?;
                host.ensure_app_dir()?;
                fs::create_dir_path(&path).map(|_| ()).map_err(fs_err)
            }))
        },
    )?;
    linker.func_wrap(
        WASI,
        "path_unlink_file",
        |mut c: Caller<'_, Host>, dirfd: i32, p: i32, pl: i32| -> i32 {
            status(with_mem(&mut c, |mem, host| {
                let path = host.resolve(mem, dirfd, p, pl)?;
                host.gate_path(true, &path, "path_unlink_file")?;
                match fs::stat_path(&path).map_err(fs_err)? {
                    (fs::NodeType::Directory, _) => Err(ERRNO_ISDIR),
                    _ => fs::delete_path(&path).map_err(fs_err),
                }
            }))
        },
    )?;
    linker.func_wrap(
        WASI,
        "path_remove_directory",
        |mut c: Caller<'_, Host>, dirfd: i32, p: i32, pl: i32| -> i32 {
            status(with_mem(&mut c, |mem, host| {
                let path = host.resolve(mem, dirfd, p, pl)?;
                host.gate_path(true, &path, "path_remove_directory")?;
                // The preopen root (`/sandbox/<app>`, two slashes) is never
                // removable by the guest; only directories below it are.
                if path.matches('/').count() < 3 {
                    return Err(ERRNO_ACCES);
                }
                match fs::stat_path(&path).map_err(fs_err)? {
                    (fs::NodeType::Directory, _) => fs::delete_path(&path).map_err(fs_err),
                    _ => Err(ERRNO_NOTDIR),
                }
            }))
        },
    )?;
    linker.func_wrap(
        WASI,
        "path_rename",
        |mut c: Caller<'_, Host>, fd: i32, p: i32, pl: i32, nfd: i32, np: i32, npl: i32| -> i32 {
            status(with_mem(&mut c, |mem, host| {
                let from = host.resolve(mem, fd, p, pl)?;
                let to = host.resolve(mem, nfd, np, npl)?;
                wasi_shim::rename_check(&host.name, &from, &to)?;
                host.gate_path(true, &from, "path_rename")?;
                host.gate_path(true, &to, "path_rename")?;
                // The shared rename gate (folder rule for agent origin).
                if !crate::kernel::fs_acl::rename_allowed(&from, &to) {
                    return Err(ERRNO_ACCES);
                }
                fs::rename_path(&from, &to).map_err(fs_err)
            }))
        },
    )?;
    linker.func_wrap(
        WASI,
        "fd_readdir",
        |mut c: Caller<'_, Host>, fd: i32, buf: i32, len: i32, cookie: i64, out: i32| -> i32 {
            status(with_mem(&mut c, |mem, host| {
                let dir = match fd as u32 {
                    PREOPEN_FD => {
                        let mut root = String::from("/sandbox/");
                        root.push_str(&host.name);
                        root
                    }
                    _ => match host.file(fd)? {
                        OpenFile::Dir { path } => path.clone(),
                        OpenFile::File { .. } => return Err(ERRNO_NOTDIR),
                    },
                };
                host.gate_path(false, &dir, "fd_readdir")?;
                let mut names: Vec<(String, u8)> = Vec::new();
                if let Ok(Some(inode)) = fs::resolve_path(&dir) {
                    let mut entries = [fs::DirListEntry::empty(); 128];
                    let n = fs::list_dir(inode, &mut entries).map_err(fs_err)?;
                    for e in entries.iter().take(n) {
                        if let Ok(nm) = core::str::from_utf8(&e.name[..e.name_len as usize]) {
                            let ty = if e.node_type == fs::NodeType::Directory {
                                FILETYPE_DIRECTORY
                            } else {
                                FILETYPE_REGULAR_FILE
                            };
                            names.push((String::from(nm), ty));
                        }
                    }
                }
                let refs: Vec<(&str, u8)> = names.iter().map(|(n, t)| (n.as_str(), *t)).collect();
                let r = wasi_shim::checked_range(mem.len(), buf as u32, len as u32)?;
                let bytes = wasi_shim::encode_dirents(&refs, cookie as u64, r.len());
                mem[r.start..r.start + bytes.len()].copy_from_slice(&bytes);
                put_u32(mem, out, bytes.len() as u32)
            }))
        },
    )?;
    Ok(())
}

/// ENOSYS stub for a declared-but-unimplemented WASI import, typed exactly as
/// the module declared it.  Results other than one i32 errno get zeros.
fn define_stub(
    linker: &mut Linker<Host>,
    name: &str,
    ty: wasmi::FuncType,
) -> Result<(), wasmi::errors::LinkerError> {
    linker.func_new(WASI, name, ty, |_c, _params, results| {
        for (i, r) in results.iter_mut().enumerate() {
            *r = match r.ty() {
                ValType::I32 if i == 0 => Val::I32(errno(ERRNO_NOSYS)),
                ValType::I32 => Val::I32(0),
                ValType::I64 => Val::I64(0),
                ValType::F32 => Val::F32(0f32.into()),
                ValType::F64 => Val::F64(0f64.into()),
                _ => return Err(Error::new("unsupported stub result type")),
            };
        }
        Ok(())
    })?;
    Ok(())
}

fn engine() -> Engine {
    let mut config = Config::default();
    config.consume_fuel(true);
    Engine::new(&config)
}

/// `(module, name, implemented?)` for every import the module declares.
pub fn declared_imports(module: &[u8]) -> Result<Vec<(String, String, bool)>, &'static str> {
    if module.len() > wasi_shim::MODULE_SIZE_MAX {
        return Err("module too large");
    }
    let m = Module::new(&engine(), module).map_err(|_| "not a valid wasm module")?;
    Ok(m.imports()
        .map(|i| {
            let implemented = i.module() == WASI && IMPLEMENTED.contains(&i.name());
            (
                String::from(i.module()),
                String::from(i.name()),
                implemented,
            )
        })
        .collect())
}

fn trap_kind(e: &Error) -> &'static str {
    match e.as_trap_code() {
        Some(code) => code.trap_message(),
        None => "host error",
    }
}

/// Run one app to completion.  `caps`/`script` are what the caller resolved
/// from the app's signed manifest (empty / NO_SCRIPT when unsigned).
pub fn run(
    name: &str,
    module: &[u8],
    args: &[&str],
    caps: CapabilitySet,
    script: ScriptId,
    opts: &RunOptions,
    console: &mut dyn Console,
) -> RunReport {
    let sha = crate::kernel::crypto::sha256(module);
    let mut report = RunReport {
        outcome: Outcome::LoadFailed("internal"),
        fuel_used: 0,
        peak_mem: 0,
        module_sha256: sha,
        write_failures: 0,
    };
    let fail = |mut r: RunReport, why: &'static str| {
        r.outcome = Outcome::LoadFailed(why);
        r
    };
    if module.len() > wasi_shim::MODULE_SIZE_MAX {
        return fail(report, "module too large");
    }
    let engine = engine();
    let Ok(module) = Module::new(&engine, module) else {
        return fail(report, "not a valid wasm module");
    };

    let mut linker = Linker::<Host>::new(&engine);
    if define_wasi(&mut linker).is_err() {
        return fail(report, "linker setup");
    }
    for import in module.imports() {
        if import.module() != WASI {
            return fail(report, "unlinked import");
        }
        if IMPLEMENTED.contains(&import.name()) {
            continue;
        }
        let ExternType::Func(ty) = import.ty() else {
            return fail(report, "unlinked import");
        };
        if define_stub(&mut linker, import.name(), ty.clone()).is_err() {
            return fail(report, "unlinked import");
        }
    }

    let mut argv = Vec::with_capacity(args.len() + 1);
    argv.push(String::from(name));
    argv.extend(args.iter().map(|a| String::from(*a)));
    let started = now_ms();
    let deadline_ms = started.saturating_add(u64::from(opts.time_limit_s) * 1000);
    // SAFETY: erase the borrow's lifetime so it can sit in the Store's data.
    // The Store is a local of this function and is dropped before `run`
    // returns, so the pointer never outlives `console`.
    let console_ptr: *mut (dyn Console + 'static) = unsafe {
        core::mem::transmute::<*mut (dyn Console + '_), *mut (dyn Console + 'static)>(console)
    };
    let host = Host {
        name: String::from(name),
        argv,
        caps,
        script,
        limits: StoreLimitsBuilder::new()
            .memory_size(opts.mem_limit)
            .memories(1)
            .tables(4)
            .table_elements(1 << 16)
            .instances(1)
            .build(),
        deadline_ms,
        stop: None,
        files: Vec::new(),
        bufs: Vec::new(),
        file_bytes: 0,
        write_failures: 0,
        last_tick_ms: started,
        denied: Vec::new(),
        console: console_ptr,
    };
    let mut store = Store::new(&engine, host);
    store.limiter(|h: &mut Host| &mut h.limits);
    // The run's identity for every capability check inside it, cleared on
    // every exit path (including the early returns below) by the guard.
    let _binding = ScriptBinding::bind(script);
    if store.set_fuel(wasi_shim::FUEL_SLICE).is_err() {
        return fail(report, "fuel setup");
    }

    let instance = match linker.instantiate_and_start(&mut store, &module) {
        Ok(i) => i,
        Err(_) => {
            // A start section may already have opened files.
            store.data_mut().flush_all();
            report.write_failures = store.data().write_failures;
            return fail(report, "instantiation failed");
        }
    };
    let Some(start) = instance.get_func(&store, "_start") else {
        store.data_mut().flush_all();
        report.write_failures = store.data().write_failures;
        return fail(report, "no _start export");
    };

    let mut slices: u64 = 0;
    let mut step = start.call_resumable(&mut store, &[], &mut []);
    let outcome = loop {
        match step {
            Ok(ResumableCall::Finished) => break Outcome::Exited(0),
            Ok(ResumableCall::OutOfFuel(inv)) => {
                slices += 1;
                crate::drivers::wdt::pet();
                if store.data_mut().console().cancel_requested() {
                    break Outcome::Interrupted;
                }
                if now_ms() >= deadline_ms {
                    break Outcome::TimedOut;
                }
                if store.set_fuel(wasi_shim::FUEL_SLICE).is_err() {
                    break Outcome::Trapped("fuel");
                }
                step = inv.resume(&mut store, &mut []);
            }
            Ok(ResumableCall::HostTrap(inv)) => {
                let e = inv.into_host_error();
                break stop_outcome(store.data().stop, &e);
            }
            Err(e) => break stop_outcome(store.data().stop, &e),
        }
    };
    report.outcome = outcome;
    let left = store.get_fuel().unwrap_or(0);
    report.fuel_used =
        slices * wasi_shim::FUEL_SLICE + (wasi_shim::FUEL_SLICE - left.min(wasi_shim::FUEL_SLICE));
    report.peak_mem = instance
        .get_export(&store, "memory")
        .and_then(Extern::into_memory)
        .map(|m| m.data(&store).len())
        .unwrap_or(0);
    store.data_mut().flush_all();
    report.write_failures = store.data().write_failures;
    drop(store);
    report
}

/// `set_current_script` for the duration of a run; `Drop` clears it so no
/// early return can leave an app's identity bound to the console.
struct ScriptBinding;

impl ScriptBinding {
    fn bind(script: ScriptId) -> Self {
        if script != NO_SCRIPT {
            sandbox_caps::set_current_script(script);
        }
        Self
    }
}

impl Drop for ScriptBinding {
    fn drop(&mut self) {
        sandbox_caps::clear_current_script();
    }
}

fn stop_outcome(stop: Option<Stop>, e: &Error) -> Outcome {
    match stop {
        Some(Stop::Exit(code)) => Outcome::Exited(code),
        Some(Stop::Interrupted) => Outcome::Interrupted,
        Some(Stop::TimedOut) => Outcome::TimedOut,
        None => match e.i32_exit_status() {
            Some(code) => Outcome::Exited(code as u32),
            None => Outcome::Trapped(trap_kind(e)),
        },
    }
}

// ---------------------------------------------------------------------------
// App store on EFS2
// ---------------------------------------------------------------------------

fn app_path(name: &str, ext: &str) -> String {
    let mut p = String::from(APP_DIR);
    p.push('/');
    p.push_str(name);
    p.push_str(ext);
    p
}

/// Read a whole file, or `None` when it does not exist.
fn read_whole(path: &str, cap: usize) -> Result<Option<Vec<u8>>, &'static str> {
    use crate::kernel::fs;
    let size = match fs::stat_path(path) {
        Ok((fs::NodeType::File, size)) => size as usize,
        Ok(_) => return Err("not a file"),
        Err(fs::FsError::NotFound) => return Ok(None),
        Err(_) => return Err("read failed"),
    };
    if size > cap {
        return Err("module too large");
    }
    let mut buf = alloc::vec![0u8; size];
    let got = fs::read_file_path(path, &mut buf).map_err(|_| "read failed")?;
    buf.truncate(got);
    Ok(Some(buf))
}

/// `<name>.wasm` bytes, `Ok(None)` if no such app.
pub fn load_module(name: &str) -> Result<Option<Vec<u8>>, &'static str> {
    read_whole(&app_path(name, ".wasm"), wasi_shim::MODULE_SIZE_MAX)
}

/// `<name>.nsmf` bytes, `Ok(None)` if the app is unsigned.
pub fn load_manifest(name: &str) -> Result<Option<Vec<u8>>, &'static str> {
    read_whole(&app_path(name, ".nsmf"), 4096)
}

/// `(name, size)` of every `<name>.wasm` in the app store, sorted.
pub fn list_apps() -> Vec<(String, u64)> {
    use crate::kernel::fs;
    let mut out = Vec::new();
    let Ok(Some(dir)) = fs::resolve_path(APP_DIR) else {
        return out;
    };
    let mut entries = [fs::DirListEntry::empty(); 64];
    let Ok(count) = fs::list_dir(dir, &mut entries) else {
        return out;
    };
    for e in entries.iter().take(count) {
        if e.node_type != fs::NodeType::File {
            continue;
        }
        let Ok(n) = core::str::from_utf8(&e.name[..e.name_len as usize]) else {
            continue;
        };
        if let Some(stem) = n.strip_suffix(".wasm") {
            if wasi_shim::valid_app_name(stem) {
                out.push((String::from(stem), e.size));
            }
        }
    }
    out.sort();
    out
}

/// Boot hook: the app store and sandbox roots exist (kernel-internal
/// writer, like the other boot-created roots), so operators can copy apps
/// in with plain `writehex`/SFTP and `/sandbox/<app>/` can be created later.
pub fn boot_init() {
    for dir in [APP_DIR, "/sandbox"] {
        if let Ok(None) = crate::kernel::fs::resolve_path(dir) {
            let _ = crate::kernel::fs::create_dir_path(dir);
        }
    }
}

// ---------------------------------------------------------------------------
// Signed grants (UCF SBX-001)
// ---------------------------------------------------------------------------

/// An installed app grant: which app owns which script id, and which exact
/// manifest bytes produced it (a changed `.nsmf` file is installed afresh,
/// and must then carry a higher manifest_version).
struct Grant {
    name: String,
    script: ScriptId,
    caps: CapabilitySet,
    manifest_sha: [u8; 32],
}

static GRANTS: spin::Mutex<Vec<Grant>> = spin::Mutex::new(Vec::new());

fn manifest_error(e: crate::kernel::sandbox::ManifestError) -> &'static str {
    use crate::kernel::sandbox::ManifestError as M;
    match e {
        M::Malformed => "manifest malformed",
        M::TrustAnchorMissing => "no sandbox trust anchor provisioned",
        M::InvalidSignature => "manifest signature invalid",
        M::ReplayedVersion => "manifest version not newer than the installed one",
        M::InvalidScriptId => "manifest script id invalid",
        M::RegistryFull => "capability registry full",
    }
}

/// Install `<name>.nsmf` once.  App-specific rules first: the id must be in
/// the app range 32..=63, must not belong to another app, and must not be a
/// slot some non-app grant owns (`manifest::install` would revoke it).
pub fn install_manifest(
    name: &str,
    bytes: &[u8],
) -> Result<(ScriptId, CapabilitySet), &'static str> {
    let id = wasi_shim::manifest_script_id(bytes).ok_or("manifest malformed")?;
    if !wasi_shim::app_id_in_range(id) {
        return Err("manifest script id outside the app range 32..63");
    }
    let sha = crate::kernel::crypto::sha256(bytes);
    let mut grants = GRANTS.lock();
    if let Some(g) = grants
        .iter()
        .find(|g| g.name == name && g.manifest_sha == sha)
    {
        return Ok((g.script, g.caps));
    }
    if grants.iter().any(|g| g.script == id && g.name != name) {
        return Err("manifest script id already used by another app");
    }
    let ours = grants.iter().any(|g| g.script == id);
    if !ours && sandbox_caps::is_registered(id) {
        return Err("manifest script id owned by a non-app grant");
    }
    let (script, caps) =
        crate::kernel::sandbox::manifest::install(bytes).map_err(manifest_error)?;
    grants.retain(|g| g.name != name);
    grants.push(Grant {
        name: String::from(name),
        script,
        caps,
        manifest_sha: sha,
    });
    Ok((script, caps))
}

/// The installed grant for `name`, if any (for `app list`; no side effects).
pub fn grant_for(name: &str) -> Option<(ScriptId, CapabilitySet)> {
    GRANTS
        .lock()
        .iter()
        .find(|g| g.name == name)
        .map(|g| (g.script, g.caps))
}

/// The capabilities `name` runs with: none if unsigned; otherwise the signed
/// grant, provided `module` is exactly the bytes it was signed for.  Every
/// failure is an `Err` — the caller refuses the run (fail closed).
pub fn resolve_caps(name: &str, module: &[u8]) -> Result<(ScriptId, CapabilitySet), &'static str> {
    let Some(bytes) = load_manifest(name)? else {
        return Ok((NO_SCRIPT, CapabilitySet::empty()));
    };
    let (script, caps) = install_manifest(name, &bytes)?;
    if sandbox_caps::verify_source_hash(script, module).is_err() {
        // capability.rs contract: a binding failure is a CapabilityDeny row.
        crate::kernel::audit::audit_log(
            0,
            crate::kernel::audit::AuditAction::CapabilityDeny,
            "sandbox_source_mismatch",
            crate::kernel::audit::AuditResult::Denied,
            crate::kernel::crypto::crc32(&script.to_le_bytes()),
        );
        return Err("module hash does not match its manifest (re-sign with make app-sign)");
    }
    Ok((script, caps))
}

/// Boot: install every `/opt/nxapps/<name>.nsmf` once, after the ops bundle
/// set the sandbox trust anchor.  Failures are audited by
/// `manifest::install`; the app is then refused at `app run`.
pub fn boot_install_manifests() {
    for name in list_manifests() {
        if let Ok(Some(bytes)) = load_manifest(&name) {
            let _ = install_manifest(&name, &bytes);
        }
    }
}

fn list_manifests() -> Vec<String> {
    use crate::kernel::fs;
    let mut out = Vec::new();
    let Ok(Some(dir)) = fs::resolve_path(APP_DIR) else {
        return out;
    };
    let mut entries = [fs::DirListEntry::empty(); 64];
    let Ok(count) = fs::list_dir(dir, &mut entries) else {
        return out;
    };
    for e in entries.iter().take(count) {
        let Ok(n) = core::str::from_utf8(&e.name[..e.name_len as usize]) else {
            continue;
        };
        if let Some(stem) = n.strip_suffix(".nsmf") {
            if wasi_shim::valid_app_name(stem) {
                out.push(String::from(stem));
            }
        }
    }
    out
}

/// Resolve the grant, audit, and run.  A refused grant never reaches the VM.
///
/// Audit (UCF SBX-001, SOC 2 CC8.1): two `AuditAction::AppRun` chain rows per
/// run — `app_run_start` (data_hash = first 4 bytes of the module SHA-256,
/// Denied if the grant is refused) and `app_run_end` (data_hash =
/// `wasi_shim::run_end_word`) — plus one structured event with the detail the
/// chain's u32 cannot carry.
pub fn launch(
    name: &str,
    module: &[u8],
    args: &[&str],
    opts: &RunOptions,
    console: &mut dyn Console,
) -> RunReport {
    use crate::kernel::audit::{audit_log, AuditAction, AuditResult};
    let sha = crate::kernel::crypto::sha256(module);
    let sha_word = u32::from_le_bytes([sha[0], sha[1], sha[2], sha[3]]);
    let grant = resolve_caps(name, module);
    audit_log(
        0,
        AuditAction::AppRun,
        "app_run_start",
        if grant.is_ok() {
            AuditResult::Success
        } else {
            AuditResult::Denied
        },
        sha_word,
    );
    let (script, caps, report) = match grant {
        Ok((script, caps)) => (
            script,
            caps,
            run(name, module, args, caps, script, opts, console),
        ),
        Err(why) => (
            NO_SCRIPT,
            CapabilitySet::empty(),
            RunReport {
                outcome: Outcome::Refused(why),
                fuel_used: 0,
                peak_mem: 0,
                module_sha256: sha,
                write_failures: 0,
            },
        ),
    };
    let (kind, code, label, result) = match report.outcome {
        Outcome::Exited(c) => (wasi_shim::OUTCOME_EXITED, c, "exited", AuditResult::Success),
        Outcome::Trapped(_) => (
            wasi_shim::OUTCOME_TRAPPED,
            0,
            "trapped",
            AuditResult::Failure,
        ),
        Outcome::Interrupted => (
            wasi_shim::OUTCOME_INTERRUPTED,
            0,
            "interrupted",
            AuditResult::Failure,
        ),
        Outcome::TimedOut => (
            wasi_shim::OUTCOME_TIMED_OUT,
            0,
            "timed-out",
            AuditResult::Failure,
        ),
        Outcome::LoadFailed(_) => (
            wasi_shim::OUTCOME_LOAD_FAILED,
            0,
            "load-failed",
            AuditResult::Failure,
        ),
        Outcome::Refused(_) => (
            wasi_shim::OUTCOME_REFUSED,
            0,
            "refused",
            AuditResult::Denied,
        ),
    };
    audit_log(
        0,
        AuditAction::AppRun,
        "app_run_end",
        result,
        wasi_shim::run_end_word(kind, code),
    );
    note_run(name, &report, label, code, script, caps);
    report
}

/// The per-run structured event.  logging.rs caps each field at 64 bytes and
/// keeps only `[A-Za-z0-9-_.:/]`, so: actor `app:<name>`, target = the full
/// 64-hex module SHA-256, reason
/// `<outcome>:<code>/id:<n>/caps:<hex>/wf:<failed write-backs>/peak:<B>/fuel:<n>`
/// (fuel last: the field truncated first if a long value overflows).
fn note_run(
    name: &str,
    report: &RunReport,
    label: &str,
    code: u32,
    script: ScriptId,
    caps: CapabilitySet,
) {
    use crate::kernel::logging::{log_event, LogCategory, LogEvent, LogOutcome};
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut target = String::with_capacity(64);
    for b in report.module_sha256 {
        target.push(HEX[(b >> 4) as usize] as char);
        target.push(HEX[(b & 15) as usize] as char);
    }
    let actor = alloc::format!("app:{name}");
    let reason = alloc::format!(
        "{label}:{code}/id:{script}/caps:{:x}/wf:{}/peak:{}/fuel:{}",
        caps.bits(),
        report.write_failures,
        report.peak_mem,
        report.fuel_used
    );
    let outcome = match report.outcome {
        Outcome::Exited(_) => LogOutcome::Success,
        Outcome::Refused(_) => LogOutcome::Denied,
        _ => LogOutcome::Failure,
    };
    log_event(LogEvent {
        tick: crate::kernel::metrics::uptime_ticks(),
        category: LogCategory::Security,
        actor: &actor,
        action: "run",
        target: &target,
        outcome,
        reason: &reason,
    });
}

/// One structured log event per (run, import) capability denial.
fn note_denied(app: &str, import: &'static str) {
    crate::kernel::logging::log_event(crate::kernel::logging::LogEvent {
        tick: crate::kernel::metrics::uptime_ticks(),
        category: crate::kernel::logging::LogCategory::Security,
        actor: "app",
        action: "capability-deny",
        target: app,
        outcome: crate::kernel::logging::LogOutcome::Denied,
        reason: import,
    });
}
