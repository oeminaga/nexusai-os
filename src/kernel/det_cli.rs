//! `detect` console verb (2026-12-09): the operator surface of `det_svc`.
//!
//! `detect on model=<path> [source=camera|hdmi|view|synth4k|synth1080] [run=inline|core] [tiles=K]
//! [score=0.25] [tasks=det[,seg][,txt] segmodel=<path> segevery=N txtevery_ms=M] | off | status
//! | bench [frames] | caption | app <name>`
//!
//! `caption` prints the newest generated text (txt layer) on the LOCAL
//! console only, through `Uart::write_echo` - the untee'd path, so the text
//! never reaches `/var/log/console.log` (or a `rec console` copy).  Same
//! human gate as on/off (agent origin, SSH and intercepted lines refused).
//!
//! Starting, stopping and benchmarking the detector are LOCAL-console
//! human actions, gated exactly like `medstream enable|disable`:
//! `local_console && !script_origin_is_agent() && !uart::is_intercept_active()`
//! (not an SSH session, not a model-authored plan step or script, not a
//! console line captured by an interceptor).  A refusal is audited as a
//! denied `detect/<verb>` row with the session principal.  `status` is
//! read-only and allowed everywhere.  No output line carries a box
//! coordinate (the console tee persists console output).
//!
//! An app starts the detector too since 2027-01-01 (owner decision;
//! `cv2.detect_on` -> `img_ffi::nexusai_det_on` -> `start` below, with its
//! own gate: the right `detect`, never an agent's script).  The console
//! rules above are unchanged.

use alloc::format;
use alloc::string::String;

use super::audit::{audit_log, AuditAction, AuditResult};
use super::det_args::{self, USAGE};
use super::det_svc::{self, Config, Source};
use crate::drivers::uart::Uart;

/// `detect app <name>` (2026-12-19, owner: the AI example as ONE command):
/// the gate and the arguments.  The app's own `/sandbox/<name>/detect.args`
/// holds what would follow `detect on`; the caller (`cli.rs`, which can
/// run commands) opens a camera, starts the detector with them, runs the
/// app and stops the detector when the app ends.  It is the OPERATOR who
/// starts detection here, with the same gate as `detect on` - a script
/// still cannot.  `None` = refused (said and, for the gate, audited).
pub fn app_args(
    name: &str,
    uart: &mut Uart,
    local_console: bool,
    principal: u32,
) -> Option<alloc::string::String> {
    let human = local_console
        && !super::python::script_origin_is_agent()
        && !crate::drivers::uart::is_intercept_active();
    if !human {
        audit_log(
            principal,
            AuditAction::Detect,
            "detect/app",
            AuditResult::Denied,
            0,
        );
        uart.write_line("detect app: refused - local console only");
        return None;
    }
    let ok_name = !name.is_empty()
        && name.len() <= 24
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if !ok_name {
        uart.write_line("detect app: usage detect app <app name>");
        return None;
    }
    let path = format!("/sandbox/{name}/detect.args");
    let mut buf = [0u8; 512];
    let read = if super::fs_acl::read_allowed(&path) {
        super::fs::read_file_path(&path, &mut buf).ok()
    } else {
        None
    };
    let text = match read {
        Some(n) if n < buf.len() => core::str::from_utf8(&buf[..n]).ok(),
        _ => None,
    };
    let line = text
        .and_then(|t| t.lines().map(str::trim).find(|l| !l.is_empty()))
        .filter(|l| det_args::line_ok(l));
    let Some(line) = line else {
        uart.write_line(&format!(
            "detect app: {path} missing or not one line of `detect on` arguments"
        ));
        return None;
    };
    Some(alloc::string::String::from(line))
}

pub fn handle(args: &str, uart: &mut Uart, local_console: bool, principal: u32) {
    let args = args.trim();
    let (verb, rest) = match args.split_once(' ') {
        Some((v, r)) => (v, r.trim()),
        None => (args, ""),
    };
    let human = local_console
        && !super::python::script_origin_is_agent()
        && !crate::drivers::uart::is_intercept_active();
    match verb {
        "" | "status" => {
            if let Some(l) = super::det_log_svc::status_line() {
                uart.write_line(&l);
            }
            for l in det_svc::status_lines() {
                uart.write_line(&l);
            }
        }
        "on" | "off" | "bench" | "caption" if !human => {
            let res = match verb {
                "on" => "detect/on",
                "off" => "detect/off",
                "caption" => "detect/caption",
                _ => "detect/bench",
            };
            audit_log(principal, AuditAction::Detect, res, AuditResult::Denied, 0);
            uart.write_line(&format!("detect {verb}: refused - local console only"));
        }
        "on" => on(rest, uart, principal),
        "caption" => caption(uart),
        "off" => match det_svc::off(principal) {
            Ok(s) => {
                uart.write_line(&format!(
                    "detect: off (captured={} detected={} dropped={} failed={} boxes={} in {} ms; buffers freed)",
                    s.stats.captured, s.stats.detected, s.stats.dropped, s.stats.failed, s.boxes, s.ms
                ));
                if let Some(sg) = s.seg {
                    uart.write_line(&format!(
                        "detect: seg done={} failed={}",
                        sg.done, sg.failed
                    ));
                }
                if let Some(t) = s.txt {
                    uart.write_line(&format!("detect: txt done={} failed={}", t.done, t.failed));
                }
                if s.staging_leaked {
                    uart.write_line("detect: RGA2 was still busy; the scaler buffer was kept (not freed) rather than reset another user's job");
                }
            }
            Err(det_svc::OffError::NotOn) => uart.write_line("detect: already off"),
            Err(det_svc::OffError::Busy) => uart.write_line("detect off: detector busy, try again"),
        },
        "bench" => {
            let n = if rest.is_empty() {
                30
            } else {
                match rest.parse::<u64>() {
                    Ok(n) if (1..=1000).contains(&n) => n,
                    _ => {
                        uart.write_line("detect bench: frames must be 1..1000");
                        return;
                    }
                }
            };
            if !det_svc::is_on() {
                uart.write_line("detect bench: detection is off (detect on ... first)");
                return;
            }
            uart.write_line("detect bench: running (Ctrl-C cancels)...");
            let r = {
                let mut cancel = || super::cli::cooperative_busy_check_cancel(uart);
                det_svc::bench(n, &mut cancel)
            };
            match r {
                Some((done, ms, last)) => {
                    let fps_x10 = if ms == 0 { 0 } else { done * 10_000 / ms };
                    uart.write_line(&format!(
                        "detect bench: {done} frames in {ms} ms = {}.{} fps; last frame ms scale={} infer={} decode={} total={}",
                        fps_x10 / 10,
                        fps_x10 % 10,
                        last[0],
                        last[1],
                        last[2],
                        last[3]
                    ));
                }
                None => {
                    uart.write_line("detect bench: stopped (cancelled, or detector busy or off)")
                }
            }
        }
        _ => uart.write_line(USAGE),
    }
}

/// Start the detector with the text that follows `detect on`: the ONE way
/// in for the console verb and for an app (`img_ffi::nexusai_det_on`).  The
/// caller has passed its own gate.  `Ok` = the lines to show, `Err` = the
/// refusal line (fixed text and the caller's own path words).
pub fn start(
    rest: &str,
    principal: u32,
    by_script: bool,
) -> Result<alloc::vec::Vec<String>, String> {
    let a = det_args::parse(rest).map_err(String::from)?;
    let source = match a.source {
        det_args::Src::Camera => Source::Camera,
        det_args::Src::Hdmi => Source::Hdmi,
        det_args::Src::View => Source::View,
        det_args::Src::Synth4k => Source::Synthetic { w: 3840, h: 2160 },
        det_args::Src::Synth1080 => Source::Synthetic { w: 1920, h: 1080 },
    };
    let exec = if a.core {
        det_svc::Exec::Core
    } else {
        det_svc::Exec::Inline
    };
    match det_svc::on(&Config {
        model_path: a.model,
        source,
        tiles: a.tiles,
        score: a.score,
        seg_model_path: a.segmodel,
        seg_every: a.seg_every,
        txt_every_ms: a.txt_every_ms,
        exec,
        principal,
        by_script,
    }) {
        Ok(()) => {
            let mut lines = alloc::vec::Vec::new();
            lines.push(format!(
                "detect: on source={} model={} tiles={} score={} tasks=det{}{}",
                source.name(),
                a.model,
                a.tiles,
                a.score,
                if a.segmodel.is_some() { ",seg" } else { "" },
                if a.txt_every_ms.is_some() { ",txt" } else { "" }
            ));
            // `run=core` only: where the model runs for this session.
            match det_svc::exec_state() {
                Some((det_svc::Exec::Core, det_svc::Exec::Core)) => lines.push(String::from(
                    "detect: run=core - the model runs on a worker core; the picture and the console do not wait for it",
                )),
                Some((det_svc::Exec::Core, _)) => lines.push(String::from(
                    "detect: run=core is not possible here (no worker core): running inline",
                )),
                _ => {}
            }
            // `log=on`: the session's own log (`det_log_svc`).
            if let Some(every) = a.log_every_ms {
                if super::det_log_svc::begin(every) {
                    audit_log(
                        principal,
                        AuditAction::Detect,
                        "detect/log",
                        AuditResult::Success,
                        0,
                    );
                    lines.push(format!(
                        "detect: log=on - one row per {every} ms at most in {} (class numbers, scores, boxes; no picture)",
                        super::det_log_svc::LOG_PATH
                    ));
                } else {
                    lines.push(String::from(
                        "detect: log=on could not be set up (busy): this session is NOT logged",
                    ));
                }
            }
            Ok(lines)
        }
        Err(e) => {
            audit_log(
                principal,
                AuditAction::Detect,
                "detect/on",
                AuditResult::Failure,
                0,
            );
            let pre = if matches!(e, det_svc::OnError::Seg(_)) {
                "seg model: "
            } else {
                ""
            };
            Err(format!("detect on: refused - {pre}{}", e.message()))
        }
    }
}

fn on(rest: &str, uart: &mut Uart, principal: u32) {
    match start(rest, principal, false) {
        Ok(lines) => {
            for l in &lines {
                uart.write_line(l);
            }
        }
        Err(line) => uart.write_line(&line),
    }
}

/// `detect caption`: the newest generated text, on the local wire only.
fn caption(uart: &mut Uart) {
    match det_svc::caption_latest() {
        Ok((c, age, _limit)) => {
            // Header (no text) may be teed; the text goes out untee'd.
            uart.write_line(&format!(
                "detect: Generated text seq={} age_ms={} len={}",
                c.seq, age, c.len
            ));
            uart.write_echo(b"Generated text (check it against the picture): ");
            uart.write_echo(c.as_bytes());
            uart.write_echo(b"\r\n");
        }
        Err(why) => uart.write_line(&format!("detect caption: none ({why})")),
    }
}
