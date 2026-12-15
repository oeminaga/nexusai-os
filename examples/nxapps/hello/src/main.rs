//! Example NexusAI OS Wasm app: an ordinary `std` Rust program built for
//! `wasm32-wasip1` and run on the device with `app run hello [args]`.
//!
//! The flags drive the sandbox's error paths for `make test-wasm-app`:
//! `--trap`, `--loop`, `--oom`, `--write`, `--echo`, `--exit N`, and (final
//! review 2026-11-04) `--bigiov`, `--flood`, `--typeahead`, `--subwrite`,
//! `--twofd`, `--renroot`.

use std::hint::black_box;
use std::io::BufRead;
use std::time::Instant;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("--trap") => {
            let v: Vec<u8> = black_box(Vec::new());
            let i = black_box(7usize);
            println!("{}", v[i]);
        }
        Some("--loop") => {
            let mut n: u64 = 0;
            loop {
                n = black_box(n.wrapping_add(1));
            }
        }
        Some("--oom") => {
            let mut hoard: Vec<Vec<u8>> = Vec::new();
            loop {
                hoard.push(black_box(vec![1u8; 1 << 20]));
            }
        }
        Some("--write") => match std::fs::write("/out.txt", "ok") {
            Ok(()) => println!("write ok"),
            Err(e) => println!("write err: {e}"),
        },
        Some("--echo") => {
            let mut line = String::new();
            let _ = std::io::stdin().lock().read_line(&mut line);
            println!("echo: {}", line.trim_end());
        }
        // One fd_write naming 1024 iovecs over the same 48 MiB buffer: the
        // kernel must short-write, never allocate the 48 GiB concatenation.
        Some("--bigiov") => {
            let v: Vec<u8> = black_box(vec![b'z'; 48 << 20]);
            let iovs: Vec<[u32; 2]> = (0..1024).map(|_| [v.as_ptr() as u32, v.len() as u32]).collect();
            let mut n: u32 = 0;
            // SAFETY: iovs and n are live for the call; the iovecs name v.
            unsafe { fd_write(1, iovs.as_ptr().cast(), 1024, &mut n) };
            eprintln!("\nbigiov nwritten={n}");
        }
        // Many cheap host calls inside one fuel slice: Ctrl-C must still work.
        Some("--flood") => {
            let dots = [b'.'; 256];
            let iov = [dots.as_ptr() as u32, dots.len() as u32];
            let mut n: u32 = 0;
            loop {
                // SAFETY: iov and n are live for the call.
                unsafe { fd_write(1, iov.as_ptr().cast(), 1, &mut n) };
            }
        }
        // Several fuel slices of work, THEN read two lines typed meanwhile.
        Some("--typeahead") => {
            let mut x: u64 = 0;
            for i in 0..40_000_000u64 {
                x = black_box(x ^ i);
            }
            let stdin = std::io::stdin();
            for _ in 0..2 {
                let mut line = String::new();
                let _ = stdin.lock().read_line(&mut line);
                println!("echo: {}", line.trim_end());
            }
            let _ = black_box(x);
        }
        Some("--subwrite") => match std::fs::write("/nosub/out.txt", "x") {
            Ok(()) => println!("subwrite ok"),
            Err(e) => println!("subwrite err: {e}"),
        },
        Some("--twofd") => {
            use std::io::Write;
            let r = (|| -> std::io::Result<String> {
                let mut a = std::fs::File::create("/two.txt")?;
                a.write_all(b"a")?;
                let mut b = std::fs::OpenOptions::new().append(true).open("/two.txt")?;
                b.write_all(b"b")?;
                drop(a);
                drop(b);
                std::fs::read_to_string("/two.txt")
            })();
            match r {
                Ok(s) => println!("twofd: {s}"),
                Err(e) => println!("twofd err: {e}"),
            }
        }
        Some("--renroot") => match std::fs::rename("/", "/x") {
            Ok(()) => println!("rename ok"),
            Err(e) => println!("rename err: {e}"),
        },
        Some("--exit") => {
            let code = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(1);
            std::process::exit(code);
        }
        _ => {
            println!("hello from wasm args={}", args.join(" "));
            let started = Instant::now();
            // Never `SystemTime::now()` here: the kernel answers the realtime
            // clock with EINVAL while the device clock is unset (it will not
            // invent 1970), and std turns that into a panic (5B board,
            // 2026-12-12: no clock yet -> "trapped: unreachable").
            match unix_secs() {
                Some(unix) => println!(
                    "rand={} t={} unix={unix}",
                    rand_u32(),
                    started.elapsed().as_secs()
                ),
                None => println!(
                    "rand={} t={} unix=unset (device clock not set)",
                    rand_u32(),
                    started.elapsed().as_secs()
                ),
            }
        }
    }
}

#[link(wasm_import_module = "wasi_snapshot_preview1")]
extern "C" {
    fn fd_write(fd: u32, iovs: *const u8, iovs_len: u32, nwritten: *mut u32) -> u16;
}

/// Wall-clock seconds straight from the WASI import, `None` while the
/// device clock is unset.  The monotonic clock (`Instant`) always works.
fn unix_secs() -> Option<u64> {
    #[link(wasm_import_module = "wasi_snapshot_preview1")]
    extern "C" {
        fn clock_time_get(id: u32, precision: u64, out: *mut u64) -> u16;
    }
    let mut ns = 0u64;
    // SAFETY: `out` points at a live u64; clock id 0 is CLOCK_REALTIME.
    let errno = unsafe { clock_time_get(0, 1_000_000, &mut ns) };
    (errno == 0).then_some(ns / 1_000_000_000)
}

/// `random_get` straight from the WASI import (std has no public RNG).
fn rand_u32() -> u32 {
    #[link(wasm_import_module = "wasi_snapshot_preview1")]
    extern "C" {
        fn random_get(buf: *mut u8, len: usize) -> u16;
    }
    let mut b = [0u8; 4];
    // SAFETY: b is a valid 4-byte buffer for the duration of the call.
    let err = unsafe { random_get(b.as_mut_ptr(), b.len()) };
    if err != 0 {
        return 0;
    }
    u32::from_le_bytes(b)
}
