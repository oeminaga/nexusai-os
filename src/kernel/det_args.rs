//! The arguments of `detect on` (2026-12-09; a leaf of its own since
//! 2027-01-01): pure, host-tested, `core` only, no heap.
//!
//! ONE parser for both ways in: the console verb (`det_cli`) and an app's
//! `cv2.detect_on()` (`img_ffi::nexusai_det_on`, owner decision 2027-01-01:
//! an app starts the detector with its own models).  A script's text is
//! untrusted, so everything is refused here by name: an unknown key, a
//! value out of range, a control character, a `;`.  The error is the whole
//! console line (fixed text, never a part of the input).

use super::det_caption::{DEFAULT_EVERY_MS, MAX_EVERY_MS, MIN_EVERY_MS};
use super::det_decode::SCORE_MIN;
use super::det_log;

/// Tiles per frame by default: 4K sweeps its 28 tiles in 6 frames.
/// Board measurement will set the real default (spec "K").
pub const DEFAULT_TILES: usize = 5;
/// Default `segevery=`: one seg run per 3 frames.
pub const DEFAULT_SEG_EVERY: u32 = 3;
/// Longest argument line taken (the size of `detect.args`' buffer).
pub const MAX_LINE: usize = 511;

pub const USAGE: &str = "detect: usage detect on model=<path> [source=camera|hdmi|view|synth4k|synth1080] [run=inline|core] [tiles=1..16] [score=0..1] [tasks=det[,seg][,txt] segmodel=<path> segevery=N txtevery_ms=M] [log=on|off logevery_ms=N] | off | status | bench [frames] | caption | app <name>";

/// `source=`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Src {
    Camera,
    Hdmi,
    View,
    Synth4k,
    Synth1080,
}

/// What `detect on` was asked to do.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Args<'a> {
    pub model: &'a str,
    pub source: Src,
    /// `run=core`.
    pub core: bool,
    pub tiles: usize,
    pub score: f32,
    /// `Some` exactly when `seg` is in `tasks=`.
    pub segmodel: Option<&'a str>,
    pub seg_every: u32,
    /// `Some` exactly when `txt` is in `tasks=`.
    pub txt_every_ms: Option<u64>,
    /// `log=on`: the period of the detection log's rows (`det_log`).
    pub log_every_ms: Option<u64>,
}

/// One line of printable ASCII without `;` (the rule of `detect.args`).
pub fn line_ok(line: &str) -> bool {
    line.len() <= MAX_LINE && line.bytes().all(|b| (0x20..0x7F).contains(&b) && b != b';')
}

/// Parse what follows `detect on`.  `Err` = the line to show.
pub fn parse(rest: &str) -> Result<Args<'_>, &'static str> {
    if !line_ok(rest) {
        return Err(USAGE);
    }
    let mut model: Option<&str> = None;
    let mut source = Src::Synth1080;
    let mut core = false;
    let mut tiles = DEFAULT_TILES;
    let mut score = SCORE_MIN;
    let mut seg_task = false;
    let mut segmodel: Option<&str> = None;
    let mut seg_every = DEFAULT_SEG_EVERY;
    let mut txt_task = false;
    let mut txt_every: Option<u64> = None;
    let mut log = false;
    let mut log_every: Option<u64> = None;
    for kv in rest.split_whitespace() {
        let Some((k, v)) = kv.split_once('=') else {
            return Err(USAGE);
        };
        match k {
            "model" => model = Some(v),
            "source" => {
                source =
                    match v {
                        "camera" => Src::Camera,
                        "hdmi" => Src::Hdmi,
                        "view" => Src::View,
                        "synth4k" => Src::Synth4k,
                        "synth1080" => Src::Synth1080,
                        _ => return Err(
                            "detect on: source must be camera, hdmi, view, synth4k or synth1080",
                        ),
                    }
            }
            "run" => {
                core = match v {
                    "inline" => false,
                    "core" => true,
                    _ => return Err("detect on: run must be inline or core"),
                }
            }
            "tiles" => match v.parse::<usize>() {
                Ok(k) if (1..=16).contains(&k) => tiles = k,
                _ => return Err("detect on: tiles must be 1..16"),
            },
            "score" => match v.parse::<f32>() {
                Ok(s) if s > 0.0 && s < 1.0 => score = s,
                _ => return Err("detect on: score must be between 0 and 1"),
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
                    return Err("detect on: tasks must be det, optionally with seg and/or txt (det,seg,txt)");
                }
                seg_task = sg;
                txt_task = tx;
            }
            "txtevery_ms" => match v.parse::<u64>() {
                Ok(n) if (MIN_EVERY_MS..=MAX_EVERY_MS).contains(&n) => txt_every = Some(n),
                _ => return Err("detect on: txtevery_ms must be 100..60000"),
            },
            "log" => {
                log = match v {
                    "on" => true,
                    "off" => false,
                    _ => return Err("detect on: log must be on or off"),
                }
            }
            "logevery_ms" => match v.parse::<u64>() {
                Ok(n) if (det_log::MIN_EVERY_MS..=det_log::MAX_EVERY_MS).contains(&n) => {
                    log_every = Some(n);
                }
                _ => return Err("detect on: logevery_ms must be 100..60000"),
            },
            "segmodel" => segmodel = Some(v),
            "segevery" => match v.parse::<u32>() {
                Ok(n) if (1..=100).contains(&n) => seg_every = n,
                _ => return Err("detect on: segevery must be 1..100"),
            },
            _ => return Err(USAGE),
        }
    }
    let Some(model) = model.filter(|m| !m.is_empty()) else {
        return Err("detect on: refused - model=<path> is required");
    };
    if seg_task && segmodel.is_none_or(str::is_empty) {
        return Err("detect on: refused - tasks=det,seg needs segmodel=<path>");
    }
    if !seg_task && segmodel.is_some() {
        return Err("detect on: refused - segmodel= needs tasks=det,seg");
    }
    if !txt_task && txt_every.is_some() {
        return Err("detect on: refused - txtevery_ms= needs txt in tasks=");
    }
    if !log && log_every.is_some() {
        return Err("detect on: refused - logevery_ms= needs log=on");
    }
    Ok(Args {
        model,
        source,
        core,
        tiles,
        score,
        segmodel,
        seg_every,
        txt_every_ms: txt_task.then(|| txt_every.unwrap_or(DEFAULT_EVERY_MS)),
        log_every_ms: log.then(|| log_every.unwrap_or(det_log::DEFAULT_EVERY_MS)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_every_option() {
        let a = parse("model=/sandbox/a/m.nxg").unwrap();
        assert_eq!(
            (a.model, a.source, a.core, a.tiles, a.seg_every),
            ("/sandbox/a/m.nxg", Src::Synth1080, false, 5, 3)
        );
        assert!((a.score - SCORE_MIN).abs() < 1e-6);
        assert!(a.segmodel.is_none() && a.txt_every_ms.is_none());
        let a = parse(
            "model=m source=view run=core tiles=16 score=0.4 tasks=det,seg,txt segmodel=s segevery=7 txtevery_ms=250",
        )
        .unwrap();
        assert_eq!(
            (a.source, a.core, a.tiles, a.seg_every),
            (Src::View, true, 16, 7)
        );
        assert_eq!((a.segmodel, a.txt_every_ms), (Some("s"), Some(250)));
        // txt without a period takes the default one.
        let a = parse("model=m tasks=det,txt").unwrap();
        assert_eq!(a.txt_every_ms, Some(DEFAULT_EVERY_MS));
        // The detection log: off unless asked for.
        assert_eq!(a.log_every_ms, None);
        assert_eq!(
            parse("model=m log=on").unwrap().log_every_ms,
            Some(det_log::DEFAULT_EVERY_MS)
        );
        assert_eq!(
            parse("model=m log=on logevery_ms=250")
                .unwrap()
                .log_every_ms,
            Some(250)
        );
        assert_eq!(parse("model=m log=off").unwrap().log_every_ms, None);
        assert!(parse("model=m logevery_ms=250").is_err());
        assert!(parse("model=m log=on logevery_ms=99").is_err());
        assert!(parse("model=m log=yes").is_err());
    }

    #[test]
    fn refusals_are_fixed_lines() {
        for (line, want) in [
            ("", "model=<path> is required"),
            ("model=", "model=<path> is required"),
            ("source=view", "model=<path> is required"),
            ("model=m source=screen", "source must be"),
            ("model=m run=npu", "run must be"),
            ("model=m tiles=0", "tiles must be"),
            ("model=m tiles=17", "tiles must be"),
            ("model=m score=1", "score must be"),
            ("model=m score=nan", "score must be"),
            ("model=m tasks=seg", "tasks must be"),
            ("model=m tasks=det,det", "tasks must be"),
            ("model=m tasks=det,seg", "needs segmodel="),
            ("model=m tasks=det,seg segmodel=", "needs segmodel="),
            ("model=m segmodel=s", "segmodel= needs tasks=det,seg"),
            ("model=m txtevery_ms=200", "needs txt in tasks="),
            (
                "model=m tasks=det,txt txtevery_ms=99",
                "txtevery_ms must be",
            ),
            (
                "model=m tasks=det,seg segmodel=s segevery=0",
                "segevery must be",
            ),
            ("model=m colour=red", "usage"),
            ("model", "usage"),
            ("model=m;detect off", "usage"),
            ("model=m\nsource=view", "usage"),
            ("model=m\u{e9}", "usage"),
        ] {
            let e = parse(line).unwrap_err();
            assert!(e.contains(want), "{line:?} -> {e}");
            // Never a part of the input.
            assert!(!e.contains("colour") && !e.contains("screen"));
        }
        let long = alloc_free_long();
        assert!(parse(core::str::from_utf8(&long).unwrap()).is_err());
    }

    /// `model=` followed by more than `MAX_LINE` bytes.
    fn alloc_free_long() -> [u8; MAX_LINE + 8] {
        let mut b = [b'a'; MAX_LINE + 8];
        b[..6].copy_from_slice(b"model=");
        b
    }
}
