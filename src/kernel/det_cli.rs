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

use alloc::format;

use super::audit::{audit_log, AuditAction, AuditResult};
use super::det_decode::SCORE_MIN;
use super::det_svc::{self, Config, Source, DEFAULT_TILES};
use crate::drivers::uart::Uart;

const USAGE: &str = "detect: usage detect on model=<path> [source=camera|hdmi|view|synth4k|synth1080] [run=inline|core] [tiles=1..16] [score=0..1] [tasks=det[,seg][,txt] segmodel=<path> segevery=N txtevery_ms=M] | off | status | bench [frames] | caption | app <name>";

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
        .filter(|l| l.bytes().all(|b| (0x20..0x7F).contains(&b) && b != b';'));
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

fn on(rest: &str, uart: &mut Uart, principal: u32) {
    let mut model: Option<&str> = None;
    let mut source = Source::Synthetic { w: 1920, h: 1080 };
    let mut tiles = DEFAULT_TILES;
    let mut score = SCORE_MIN;
    let mut seg_task = false;
    let mut segmodel: Option<&str> = None;
    let mut seg_every = det_svc::DEFAULT_SEG_EVERY;
    let mut txt_task = false;
    let mut txt_every: Option<u64> = None;
    let mut exec = det_svc::Exec::Inline;
    for kv in rest.split_whitespace() {
        let Some((k, v)) = kv.split_once('=') else {
            uart.write_line(USAGE);
            return;
        };
        match k {
            "model" => model = Some(v),
            "source" => match Source::parse(v) {
                Some(s) => source = s,
                None => {
                    uart.write_line(
                        "detect on: source must be camera, hdmi, view, synth4k or synth1080",
                    );
                    return;
                }
            },
            "run" => match det_svc::Exec::parse(v) {
                Some(e) => exec = e,
                None => {
                    uart.write_line("detect on: run must be inline or core");
                    return;
                }
            },
            "tiles" => match v.parse::<usize>() {
                Ok(k) if (1..=16).contains(&k) => tiles = k,
                _ => {
                    uart.write_line("detect on: tiles must be 1..16");
                    return;
                }
            },
            "score" => match v.parse::<f32>() {
                Ok(s) if s > 0.0 && s < 1.0 => score = s,
                _ => {
                    uart.write_line("detect on: score must be between 0 and 1");
                    return;
                }
            },
            "tasks" => {
                let (mut d, mut sg, mut tx, mut bad) = (false, false, false, false);
                for t in v.split(',') {
                    match t {
                        "det" if !d => d = true,
                        "seg" if !sg => sg = true,
                        "txt" if !tx => tx = true,
                        _ => bad = true,
                    }
                }
                if bad || !d {
                    uart.write_line("detect on: tasks must be det, optionally with seg and/or txt (det,seg,txt)");
                    return;
                }
                seg_task = sg;
                txt_task = tx;
            }
            "txtevery_ms" => match v.parse::<u64>() {
                Ok(n)
                    if (super::det_caption::MIN_EVERY_MS..=super::det_caption::MAX_EVERY_MS)
                        .contains(&n) =>
                {
                    txt_every = Some(n)
                }
                _ => {
                    uart.write_line("detect on: txtevery_ms must be 100..60000");
                    return;
                }
            },
            "segmodel" => segmodel = Some(v),
            "segevery" => match v.parse::<u32>() {
                Ok(n) if (1..=100).contains(&n) => seg_every = n,
                _ => {
                    uart.write_line("detect on: segevery must be 1..100");
                    return;
                }
            },
            _ => {
                uart.write_line(USAGE);
                return;
            }
        }
    }
    let Some(model_path) = model else {
        uart.write_line("detect on: refused - model=<path> is required");
        return;
    };
    if seg_task && segmodel.is_none() {
        uart.write_line("detect on: refused - tasks=det,seg needs segmodel=<path>");
        return;
    }
    if !seg_task && segmodel.is_some() {
        uart.write_line("detect on: refused - segmodel= needs tasks=det,seg");
        return;
    }
    if !txt_task && txt_every.is_some() {
        uart.write_line("detect on: refused - txtevery_ms= needs txt in tasks=");
        return;
    }
    let txt_every_ms = txt_task.then(|| txt_every.unwrap_or(super::det_caption::DEFAULT_EVERY_MS));
    match det_svc::on(&Config {
        model_path,
        source,
        tiles,
        score,
        seg_model_path: segmodel,
        seg_every,
        txt_every_ms,
        exec,
        principal,
    }) {
        Ok(()) => {
            uart.write_line(&format!(
                "detect: on source={} model={model_path} tiles={tiles} score={score} tasks=det{}{}",
                source.name(),
                if segmodel.is_some() { ",seg" } else { "" },
                if txt_every_ms.is_some() { ",txt" } else { "" }
            ));
            // `run=core` only: where the model runs for this session.
            match det_svc::exec_state() {
                Some((det_svc::Exec::Core, det_svc::Exec::Core)) => uart.write_line(
                    "detect: run=core - the model runs on a worker core; the picture and the console do not wait for it",
                ),
                Some((det_svc::Exec::Core, _)) => uart.write_line(
                    "detect: run=core is not possible here (no worker core): running inline",
                ),
                _ => {}
            }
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
            uart.write_line(&format!("detect on: refused - {pre}{}", e.message()));
        }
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
