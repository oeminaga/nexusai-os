//! `safety_mcu_emu [--unix <socket>] <scenario.json> [timeline.json]`
//!
//! Runs the emulated safety MCU in wall-clock time.  Link frames travel over
//! stdin/stdout, or with `--unix` over a Unix socket (QEMU's
//! `-chardev socket,...,server=on` behind the guest's second UART); either
//! way as the byte stream of `src/kernel/safety_stream.rs`: each frame
//! prefixed with its length as a little-endian u16, re-synchronised on
//! garbage.  The peer is a host running the NexusAI end of the safety link.
//! Annunciation changes (what the real MCU would sound and light) are
//! printed to stderr, and so is `DISPLAY_FAIL on|off`, the MCU's verdict on
//! the host's screen (the QEMU test reads it).
//!
//! The device key is all zeros unless `NXSAFE_EMU_KEY` holds 64 hex digits;
//! the host must use the same key.

use nxsafe_link::alarm_id;
use nxsafe_link::frame::MAX_FRAME;
use nxsafe_link::msg::{SIGNAL_NONE, TECH_DISPLAY_FAIL};
use safety_mcu_emu::safety_stream::{self, Deframer, MAX_STREAM};
use safety_mcu_emu::timeline::Timeline;
use safety_mcu_emu::Emu;
use std::io::{Read, Write};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const STEP: Duration = Duration::from_millis(10);

fn device_key() -> Result<[u8; 32], String> {
    let Ok(hex) = std::env::var("NXSAFE_EMU_KEY") else {
        return Ok([0; 32]);
    };
    let hex = hex.trim();
    if hex.len() != 64 {
        return Err("NXSAFE_EMU_KEY must be 64 hex digits".into());
    }
    let mut key = [0u8; 32];
    for (i, byte) in key.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16)
            .map_err(|_| "NXSAFE_EMU_KEY must be 64 hex digits".to_string())?;
    }
    Ok(key)
}

const USAGE: &str = "usage: safety_mcu_emu [--unix <socket>] <scenario.json> [timeline.json]";

/// The byte stream to the host: stdin/stdout, or one Unix socket.
fn transport(socket: Option<String>) -> Result<(Box<dyn Read + Send>, Box<dyn Write>), String> {
    match socket {
        None => Ok((Box::new(std::io::stdin()), Box::new(std::io::stdout()))),
        Some(path) => {
            let stream = std::os::unix::net::UnixStream::connect(&path)
                .map_err(|e| format!("{path}: {e}"))?;
            let reader = stream.try_clone().map_err(|e| format!("{path}: {e}"))?;
            Ok((Box::new(reader), Box::new(stream)))
        }
    }
}

fn run() -> Result<(), String> {
    let mut args = std::env::args().skip(1).peekable();
    let socket = if args.peek().map(String::as_str) == Some("--unix") {
        args.next();
        Some(args.next().ok_or(USAGE)?)
    } else {
        None
    };
    let scenario_path = args.next().ok_or(USAGE)?;
    let scenario = std::fs::read(&scenario_path).map_err(|e| format!("{scenario_path}: {e}"))?;
    let timeline = match args.next() {
        Some(path) => Timeline::parse(&std::fs::read(&path).map_err(|e| format!("{path}: {e}"))?)?,
        None => Timeline::empty(),
    };
    let mut emu = Emu::new(&scenario, timeline, device_key()?)?;

    let (mut reader, mut writer) = transport(socket)?;

    // Frames from the host arrive on a thread so the 10 ms step never blocks.
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    std::thread::spawn(move || {
        let mut deframer = Deframer::new();
        let mut chunk = [0u8; 256];
        let mut frame = [0u8; MAX_FRAME];
        loop {
            let n = match reader.read(&mut chunk) {
                Ok(0) | Err(_) => return,
                Ok(n) => n,
            };
            let mut rest = &chunk[..n];
            loop {
                let took = deframer.push(rest);
                rest = &rest[took..];
                while let Some(len) = deframer.pop(&mut frame) {
                    if tx.send(frame[..len].to_vec()).is_err() {
                        return;
                    }
                }
                if rest.is_empty() {
                    break;
                }
            }
        }
    });

    let mut send = |frame: &[u8]| -> Result<(), String> {
        let mut bytes = [0u8; MAX_STREAM];
        let n = safety_stream::encode(frame, &mut bytes).ok_or("frame too long")?;
        writer
            .write_all(&bytes[..n])
            .and_then(|()| writer.flush())
            .map_err(|e| format!("link: {e}"))
    };

    let start = Instant::now();
    let mut last = None;
    let mut display_fail = false;
    let display_fail_id = alarm_id::technical(TECH_DISPLAY_FAIL, SIGNAL_NONE);
    let mut out = [0u8; MAX_FRAME];
    loop {
        let now_ms = start.elapsed().as_millis() as u64;
        while let Ok(frame) = rx.try_recv() {
            let n = emu.core().link_rx(&frame, now_ms, &mut out);
            if n > 0 {
                send(&out[..n])?;
            }
        }
        emu.step(now_ms);
        loop {
            let n = emu.core().next_frame(now_ms, &mut out);
            if n == 0 {
                break;
            }
            send(&out[..n])?;
        }
        let ann = emu.core().annunciation(now_ms);
        if last != Some(ann) {
            eprintln!("[{now_ms:>8} ms] {ann:?}");
            last = Some(ann);
        }
        let failing = emu.core().alarms().any(|a| a.id == display_fail_id);
        if failing != display_fail {
            display_fail = failing;
            eprintln!(
                "[{now_ms:>8} ms] DISPLAY_FAIL {}",
                if failing { "on" } else { "off" }
            );
        }
        if emu.core().take_ap_reset() {
            eprintln!("[{now_ms:>8} ms] AP_RESET requested");
        }
        std::thread::sleep(STEP);
    }
}

fn main() {
    if let Err(e) = run() {
        eprintln!("safety_mcu_emu: {e}");
        std::process::exit(2);
    }
}
