//! Frame-slot state machine for the real-time detection pipeline
//! (2026-12-09): pure leaf, host-tested, `core` only, no allocation.
//!
//! Capture runs at the camera's rate and must NEVER wait for the detector
//! (a stalled NPU would otherwise freeze the live picture and back-pressure
//! the UVC/HDMI ring).  Detection is slower and wants the NEWEST frame, not
//! the next one in line: an answer about a frame two seconds old is worse
//! than a skipped frame.  So the pipeline is a small set of frame slots
//! (triple buffering at N = 3) with newest-wins semantics:
//!
//!   Free -> (`on_capture`) Writing -> (`capture_done`) Ready(seq)
//!        -> (`take_for_detect`) Detecting -> (`detect_done`) Free
//!
//! * `on_capture` reclaims a Writing slot whose `capture_done` never came
//!   (counted dropped) and hands back a Free slot.  `capture_done(slot, seq)`
//!   supersedes every older Ready frame (they will never be detected: counted
//!   in `dropped`); a call whose `seq` is not the slot's Writing seq is a stale
//!   completion of a reclaimed slot and is ignored, so it can never promote
//!   the slot's re-issued frame.  At most one slot is Writing, one Ready and
//!   one Detecting, so with N >= 3 (checked at compile time in `new`) a Free
//!   slot always exists and capture never blocks.
//! * A Detecting slot is never handed to capture: the NPU/CPU is reading it.
//! * `dropped` = frames that will never be detected (captured - detected -
//!   what is still queued or in flight).
//!
//! Capture is concurrent with detection (the HDMI-RX/UVC DMA fills one slot
//! while the NPU reads another), so a slot is Writing between `on_capture`
//! and `capture_done` and the detector can only ever take Ready slots.  The
//! caller serialises the calls themselves (one lock); this leaf holds no
//! atomics.
//!
//! Every `Detections` carries the `seq` of the frame it describes, so a
//! consumer (overlay, export) can never attribute a box to the wrong frame.

/// Most boxes one frame can report; fixed so `Detections` needs no heap.
pub const MAX_BOXES: usize = 100;

/// One detected object, in source-frame pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Box {
    pub x: u16,
    pub y: u16,
    pub w: u16,
    pub h: u16,
    pub class: u16,
    /// Confidence x 1000 (0..=1000); integer so host and board agree.
    pub score_x1000: u16,
}

/// Result for ONE frame.  `seq` ties it to the capture that produced it.
#[derive(Clone, Copy, Debug)]
pub struct Detections {
    pub seq: u64,
    pub t_ms: u64,
    pub n: usize,
    pub boxes: [Box; MAX_BOXES],
}

impl Detections {
    pub const fn empty(seq: u64, t_ms: u64) -> Self {
        Self {
            seq,
            t_ms,
            n: 0,
            boxes: [Box {
                x: 0,
                y: 0,
                w: 0,
                h: 0,
                class: 0,
                score_x1000: 0,
            }; MAX_BOXES],
        }
    }

    /// Append a box; false (and nothing stored) when full.
    pub fn push(&mut self, b: Box) -> bool {
        if self.n >= MAX_BOXES {
            return false;
        }
        self.boxes[self.n] = b;
        self.n += 1;
        true
    }

    pub fn as_slice(&self) -> &[Box] {
        &self.boxes[..self.n]
    }
}

/// Counters + last-frame stage timings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub captured: u64,
    pub detected: u64,
    pub dropped: u64,
    /// Frames whose detection failed (a model run errored): freed, never
    /// published, not counted in `detected`.
    pub failed: u64,
    /// Milliseconds: [scale, infer, decode, total] of the last frame.
    pub last_ms: [u32; 4],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SlotState {
    Free,
    /// Capture DMA is filling it; invisible to the detector.
    Writing(u64),
    Ready(u64),
    Detecting(u64),
}

/// `N` frame slots (N >= 3 for the never-blocks guarantee).
pub struct Slots<const N: usize> {
    state: [SlotState; N],
    pub stats: Stats,
}

impl<const N: usize> Slots<N> {
    /// Compile-time guard: fewer than three slots breaks the never-blocks
    /// guarantee (Writing + Ready + Detecting need one slot each).
    const AT_LEAST_THREE: () = assert!(N >= 3, "det_pipeline::Slots needs N >= 3");

    pub const fn new() -> Self {
        let () = Self::AT_LEAST_THREE;
        Self {
            state: [SlotState::Free; N],
            stats: Stats {
                captured: 0,
                detected: 0,
                dropped: 0,
                failed: 0,
                last_ms: [0; 4],
            },
        }
    }

    /// A new frame starts arriving: return the slot the DMA fills.  The slot
    /// is Writing (never offered to the detector) until `capture_done`.  With
    /// N >= 3 there is at most one Writing, one Ready and one Detecting, so a
    /// Free slot always exists.  A Writing slot whose `capture_done` never
    /// came (lost frame) is reclaimed and counted dropped.
    pub fn on_capture(&mut self, seq: u64) -> Option<usize> {
        self.stats.captured += 1;
        for s in self.state.iter_mut() {
            if matches!(*s, SlotState::Writing(_)) {
                *s = SlotState::Free;
                self.stats.dropped += 1;
            }
        }
        let i = self.state.iter().position(|s| *s == SlotState::Free)?;
        self.state[i] = SlotState::Writing(seq);
        Some(i)
    }

    /// The DMA finished `slot`: it becomes Ready and supersedes every older
    /// Ready frame (newest wins; they are counted dropped).  Ignored when
    /// the slot is not Writing `seq` (a stale completion of a slot that was
    /// reclaimed and re-issued to a newer frame must not promote it).
    pub fn capture_done(&mut self, slot: usize, seq: u64) {
        let q = match self.state.get(slot) {
            Some(SlotState::Writing(q)) if *q == seq => *q,
            _ => return,
        };
        for s in self.state.iter_mut() {
            if matches!(*s, SlotState::Ready(_)) {
                *s = SlotState::Free;
                self.stats.dropped += 1;
            }
        }
        self.state[slot] = SlotState::Ready(q);
    }

    /// Detector wants work: the newest Ready frame, marked Detecting.  None
    /// when nothing is ready or a detection is already in flight (one at a
    /// time: the accelerator is not re-entrant).
    pub fn take_for_detect(&mut self) -> Option<(usize, u64)> {
        if self
            .state
            .iter()
            .any(|s| matches!(s, SlotState::Detecting(_)))
        {
            return None;
        }
        let mut best: Option<(usize, u64)> = None;
        for (i, s) in self.state.iter().enumerate() {
            if let SlotState::Ready(q) = *s {
                if best.is_none_or(|(_, b)| q > b) {
                    best = Some((i, q));
                }
            }
        }
        let (i, q) = best?;
        self.state[i] = SlotState::Detecting(q);
        Some((i, q))
    }

    /// Detection of `slot` finished; the slot is free again.  A slot that is
    /// not Detecting is ignored (a stale or duplicate completion).
    pub fn detect_done(&mut self, slot: usize) {
        if let Some(s) = self.state.get_mut(slot) {
            if matches!(*s, SlotState::Detecting(_)) {
                *s = SlotState::Free;
                self.stats.detected += 1;
            }
        }
    }

    /// Detection of `slot` FAILED: the slot is free again and the frame is
    /// counted in `failed`, never in `detected` (nothing may be published
    /// for it).  A slot that is not Detecting is ignored.
    pub fn detect_failed(&mut self, slot: usize) {
        if let Some(s) = self.state.get_mut(slot) {
            if matches!(*s, SlotState::Detecting(_)) {
                *s = SlotState::Free;
                self.stats.failed += 1;
            }
        }
    }

    /// A completed frame was refused before it reached a slot (its capture
    /// time could not be stated honestly): counted captured and dropped.
    pub fn skip_capture(&mut self) {
        self.stats.captured += 1;
        self.stats.dropped += 1;
    }

    /// Record stage timings of the last frame.
    pub fn record_ms(&mut self, scale: u32, infer: u32, decode: u32) {
        self.stats.last_ms = [
            scale,
            infer,
            decode,
            scale.saturating_add(infer).saturating_add(decode),
        ];
    }
}

impl<const N: usize> Default for Slots<N> {
    fn default() -> Self {
        Self::new()
    }
}

/// Slack added to the late-poll limit for timer/pump jitter.
pub const STAMP_MARGIN_MS: u64 = 2;

/// Honest capture time for a frame found by a polled ping-pong source
/// (HDMI-RX, 2026-12-09 review rounds 4-5).
///
/// `prev_success_ms` = time of the previous poll that FOUND a finished frame
/// and handed the copied buffer back to the DMA (None at start, after a
/// dropped/late frame's own swap it is that poll, and None again when a
/// frame-done arrived during the copy - a missed frame, see `det_svc`).
/// The buffer copied now was last written by the newest frame that STARTED
/// before that swap, so it started after `prev_success - true period`.
///
/// * `None` = DROP: no previous success, time went backwards, or too long
///   since it (`now - prev_success > 2 * period + margin`: the frame may be
///   older than a period or two and its age is not known well enough).
/// * `Some(prev_success - period)`: with `period_ms` >= the true frame
///   period this is never NEWER than the copied frame's real start (it may
///   be older: ages only err towards withdrawal).
pub fn capture_stamp(now_ms: u64, prev_success_ms: Option<u64>, period_ms: u64) -> Option<u64> {
    let prev = prev_success_ms?;
    let gap = now_ms.checked_sub(prev)?;
    if gap > 2 * period_ms + STAMP_MARGIN_MS {
        return None;
    }
    Some(prev.saturating_sub(period_ms))
}

/// How the overlay draws a result of this age (spec addendum, medical
/// timing): solid while at most two frame periods old, DASHED when older
/// (the picture has moved on; the box may lag the object), REMOVED past
/// 500 ms (never shown stale-as-current; `det_svc::STALE_MS`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OverlayAge {
    Solid,
    Dashed,
    Removed,
}

/// Withdraw limit of `overlay_age` (equals `det_svc::STALE_MS`).
pub const OVERLAY_REMOVE_MS: u64 = 500;

/// Pure age policy for one drawn result; `period_ms` = the measured frame
/// period (0 = unknown: anything older than 0 ms is dashed).
pub fn overlay_age(age_ms: u64, period_ms: u64) -> OverlayAge {
    if age_ms > OVERLAY_REMOVE_MS {
        OverlayAge::Removed
    } else if age_ms > period_ms.saturating_mul(2) {
        OverlayAge::Dashed
    } else {
        OverlayAge::Solid
    }
}

/// Frame period assumed when the source's own is unknown (30 fps).
pub const OVERLAY_PERIOD_FALLBACK_MS: u64 = 33;

/// The period `overlay_age` dashes against: the VIDEO source's frame period
/// (fix round 1) - never the spacing of detection results, which is the
/// detector's rate (a 5 Hz detector on 30 fps video must dash at ~67 ms,
/// not ~400 ms).  `None` / 0 = unknown -> 33 ms.
pub fn overlay_period_ms(source_period_ms: Option<u64>) -> u64 {
    match source_period_ms {
        Some(p) if p > 0 => p,
        _ => OVERLAY_PERIOD_FALLBACK_MS,
    }
}

/// Next known source period (fix round 2): a contended read (`Err`) KEEPS
/// the last known period (a `try_lock` miss must not loosen dashing to the
/// 33 ms fallback's 66 ms); `Ok(None)` = the source has none; `Ok(Some)` =
/// the period now.
pub fn overlay_period_update(last: Option<u64>, read: Result<Option<u64>, ()>) -> Option<u64> {
    match read {
        Ok(Some(p)) if p > 0 => Some(p),
        Ok(_) => None,
        Err(()) => last,
    }
}

// ── Picture / result pairing (2026-12-09, Task 11 fix round 2) ─────────────
//
// A `video src=detect` pane shows the frame a result was computed on and
// that result's boxes.  Both come from ONE locked read (`det_svc::
// pair_into`); this rule decides what the pane holds.  A contended read
// keeps the previous matched pair as one unit, and that held pair gets its
// own age check, so a stalled reader never shows a picture older than the
// freshness limit.

/// What one pairing read returned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PairRead {
    /// A published result (picture + boxes of frame `seq`, captured at `t_ms`).
    Fresh { seq: u64, t_ms: u64 },
    /// The service lock was contended: nothing was read.
    Busy,
    /// Off, no result yet, or withdrawn.
    Gone,
}

/// What the pane does with its held pair.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PairAction {
    /// Replace the held pair with the one read (picture and boxes together).
    Take,
    /// Keep the held pair (or keep showing nothing).
    Keep,
    /// Drop the held pair: the pane has no picture and draws no layers.
    Withdraw,
}

/// `held` = (seq, capture ms) of the pair on screen, if any.
#[must_use]
pub fn pair_step(
    held: Option<(u64, u64)>,
    read: PairRead,
    now_ms: u64,
    stale_ms: u64,
) -> PairAction {
    match (held, read) {
        (Some((h, _)), PairRead::Fresh { seq, .. }) if h == seq => PairAction::Keep,
        (_, PairRead::Fresh { .. }) => PairAction::Take,
        (Some((_, t)), PairRead::Busy) if now_ms.saturating_sub(t) > stale_ms => {
            PairAction::Withdraw
        }
        (Some(_), PairRead::Gone) => PairAction::Withdraw,
        _ => PairAction::Keep,
    }
}

/// A layer (boxes, mask) is drawn over the picture only when it describes
/// that very frame.
#[must_use]
pub fn layer_matches(picture_seq: Option<u64>, layer_seq: u64) -> bool {
    picture_seq == Some(layer_seq)
}

/// How a layer computed on frame `layer_seq` (captured `layer_t`) is drawn
/// over the picture of frame `pic_seq` (captured `pic_t`) on a paired
/// `src=detect` pane (Task 11 fix round 3).  Seg runs every `segevery`
/// frames, so its newest map usually describes an EARLIER frame than the
/// picture: hiding it in between would read as a changing finding.  Its
/// own frame: Solid.  An earlier frame: Dashed (aged: outline only, no
/// fill) until it is older than `OVERLAY_REMOVE_MS` relative to the
/// picture, then Removed.  A NEWER frame than the picture is never drawn
/// over it.  Det stays exact-match (`layer_matches`).  The caller still
/// applies the wall-clock `overlay_age` of the layer itself.
#[must_use]
pub fn paired_layer_age(pic_seq: u64, pic_t: u64, layer_seq: u64, layer_t: u64) -> OverlayAge {
    if layer_seq > pic_seq {
        OverlayAge::Removed
    } else if layer_seq == pic_seq {
        OverlayAge::Solid
    } else if pic_t.saturating_sub(layer_t) > OVERLAY_REMOVE_MS {
        OverlayAge::Removed
    } else {
        OverlayAge::Dashed
    }
}

/// The more severe of two ages (Removed > Dashed > Solid).
#[must_use]
pub fn worse_age(a: OverlayAge, b: OverlayAge) -> OverlayAge {
    let rank = |x: OverlayAge| match x {
        OverlayAge::Solid => 0,
        OverlayAge::Dashed => 1,
        OverlayAge::Removed => 2,
    };
    if rank(a) >= rank(b) {
        a
    } else {
        b
    }
}

// ---- Live pane colour copy (2026-12-10, live video pane Task 3) ----
//
// Owner rule "frame + boxes same": the live pane shows a picture ONLY with
// the results computed on that very frame.  The colour copy is therefore
// made when a result is PUBLISHED, from that result's own (still pinned)
// slot, and the pair is replaced as one unit.  A copy that was skipped
// (RGA2 busy with the detector's tile crop, a geometry change, no pane
// asked yet) leaves the previous COMPLETE pair in place: its results are
// never drawn over another frame's picture.

/// Largest colour copy: one 4K pane.
pub const LIVE_MAX_W: u32 = 3840;
pub const LIVE_MAX_H: u32 = 2160;

/// Size of the colour copy of a `src` frame for a `pane`: contain-fit in
/// whole pixels, never larger than the source (no upscaled copy: the pane
/// scales on draw), capped at `LIVE_MAX_W` x `LIVE_MAX_H`.  None when
/// either side is empty.
#[must_use]
pub fn live_copy_size(src: (u32, u32), pane: (u32, u32)) -> Option<(u32, u32)> {
    let (sw, sh) = src;
    let pw = pane.0.min(LIVE_MAX_W).min(sw);
    let ph = pane.1.min(LIVE_MAX_H).min(sh);
    if sw == 0 || sh == 0 || pw == 0 || ph == 0 {
        return None;
    }
    // Contain: the tighter axis decides (u64: 4K * 4K fits easily).
    let (w, h) = if u64::from(pw) * u64::from(sh) <= u64::from(ph) * u64::from(sw) {
        (pw, (u64::from(sh) * u64::from(pw) / u64::from(sw)) as u32)
    } else {
        ((u64::from(sw) * u64::from(ph) / u64::from(sh)) as u32, ph)
    };
    (w > 0 && h > 0).then_some((w, h))
}

/// How the colour copy of one published frame is made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopyPlan {
    /// No copy for this frame (counted); the previous pair stays.
    Skip,
    /// RGA2 scaled blit (idle engine only: the detector's crop comes first).
    Rga { w: u32, h: u32 },
    /// CPU nearest sample (no RGA2 in this build/board).
    Cpu { w: u32, h: u32 },
}

/// `slot_len` = bytes the slot really holds: a source whose geometry
/// changed under us (claimed `src` larger than the buffer) is skipped,
/// never read past.  With RGA2 present a busy engine means skip, not a CPU
/// copy on the pump's time budget.
#[must_use]
pub fn live_copy_plan(
    src: (u32, u32),
    slot_len: usize,
    bpp: usize,
    pane: (u32, u32),
    rga_present: bool,
    rga_busy: bool,
) -> CopyPlan {
    let need = (src.0 as usize)
        .saturating_mul(src.1 as usize)
        .saturating_mul(bpp);
    if need == 0 || need > slot_len {
        return CopyPlan::Skip;
    }
    let Some((w, h)) = live_copy_size(src, pane) else {
        return CopyPlan::Skip;
    };
    match (rga_present, rga_busy) {
        (true, true) => CopyPlan::Skip,
        (true, false) => CopyPlan::Rga { w, h },
        (false, _) => CopyPlan::Cpu { w, h },
    }
}

/// A copy pending longer than this is abandoned (fix round 2).
pub const LIVE_PENDING_TIMEOUT_MS: u64 = 100;

/// What `LivePairs::poll` did.  `Completed` / `TimedOut` = the caller
/// / `Foreign` = the caller releases the slot it pinned for the copy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LivePoll {
    Idle,
    Waiting,
    Completed,
    TimedOut,
    /// Idle under a newer job generation: dropped, never promoted.
    Foreign,
}

/// One complete pair as read by the pane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LivePairRead<T: Copy> {
    pub seq: u64,
    pub t_ms: u64,
    /// Size of the colour copy.
    pub pic: (u32, u32),
    /// The results of frame `seq` (the service stores `Detections`).
    pub payload: T,
    /// `seq` differs from what the reader holds: copy the picture.
    pub new: bool,
}

/// The newest COMPLETE pair (picture + its own results).
pub struct LivePairs<T: Copy> {
    pair: Option<(u64, u64, (u32, u32), T)>,
    /// A copy RGA2 is still writing (fix round 1, 2026-12-10: the pump
    /// never waits on RGA2).  It becomes the pair only on
    /// `complete_pending`; meanwhile the buffer is being overwritten, so
    /// the old pair is offered only to a reader that already holds it.
    pending: Option<(u64, u64, (u32, u32), T)>,
    /// When the pending copy was submitted (ms).
    pending_since: u64,
    /// RGA2 job generation recorded right after our submit.
    pending_gen: u64,
    /// A timed-out copy may still be written by RGA2: the buffer is not
    /// read or reused until the engine is idle (fix round 2, 2026-12-10).
    quarantined: bool,
    /// Published results whose copy was skipped.
    pub skipped: u64,
}

impl<T: Copy> Default for LivePairs<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: Copy> LivePairs<T> {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            pair: None,
            pending: None,
            pending_since: 0,
            pending_gen: 0,
            quarantined: false,
            skipped: 0,
        }
    }

    /// A result of frame `seq` was published; `copied` = the copy of THAT
    /// frame is complete (its size), None = skipped (pair unchanged).
    pub fn on_publish(&mut self, seq: u64, t_ms: u64, payload: T, copied: Option<(u32, u32)>) {
        match copied {
            Some(pic) => self.pair = Some((seq, t_ms, pic, payload)),
            None => self.skipped += 1,
        }
    }

    /// A copy of frame `seq` was submitted to RGA2 and is not done yet.
    pub fn on_pending(
        &mut self,
        seq: u64,
        t_ms: u64,
        payload: T,
        pic: (u32, u32),
        now_ms: u64,
        job_gen: u64,
    ) {
        self.pending = Some((seq, t_ms, pic, payload));
        self.pending_since = now_ms;
        self.pending_gen = job_gen;
    }

    /// The buffer may neither be read nor receive a new copy.
    #[must_use]
    pub fn in_use(&self) -> bool {
        self.pending.is_some() || self.quarantined
    }

    /// Advance the copy state.  The caller has ALREADY invalidated the
    /// destination when `rga_busy` is false and a copy is pending (the CPU
    /// must not read lines cached before RGA2 wrote).  Pending longer than
    /// `LIVE_PENDING_TIMEOUT_MS` = abandoned: counted skipped, the pair is
    /// gone (its bytes may be half overwritten) and the buffer is
    /// quarantined until the engine is idle.
    pub fn poll(&mut self, now_ms: u64, rga_busy: bool, job_gen: u64) -> LivePoll {
        if self.pending.is_some() {
            if !rga_busy && job_gen == self.pending_gen {
                self.complete_pending();
                return LivePoll::Completed;
            }
            if !rga_busy {
                // Idle, but another kick or a reset came after ours (security
                // review 2026-12-10): our copy is not proven complete.  It is
                // dropped and counted; the previous pair goes too, because
                // our job may have partly overwritten the one shared buffer
                // before it was cut off - a torn picture under its old boxes
                // would break the same-frame rule.
                self.pending = None;
                self.pair = None;
                self.skipped += 1;
                return LivePoll::Foreign;
            }
            if now_ms.saturating_sub(self.pending_since) > LIVE_PENDING_TIMEOUT_MS {
                self.pending = None;
                self.pair = None;
                self.quarantined = true;
                self.skipped += 1;
                return LivePoll::TimedOut;
            }
            return LivePoll::Waiting;
        }
        if self.quarantined && !rga_busy {
            self.quarantined = false;
        }
        LivePoll::Idle
    }

    #[must_use]
    pub fn pending(&self) -> bool {
        self.pending.is_some()
    }

    /// RGA2 reported the submitted copy done: it is the pair now.
    pub fn complete_pending(&mut self) {
        if let Some(p) = self.pending.take() {
            self.pair = Some(p);
        }
    }

    /// The picture buffer is gone (resized, freed): no pair any more.
    pub fn clear(&mut self) {
        self.pair = None;
        self.pending = None;
        self.quarantined = false;
    }

    #[must_use]
    pub fn read(&self, held_seq: u64) -> Option<LivePairRead<T>> {
        // A copy in flight (or an abandoned one RGA2 may still write) owns
        // the buffer: nothing is read from it, whatever the reader holds.
        if self.in_use() {
            return None;
        }
        self.pair.map(|(seq, t_ms, pic, payload)| LivePairRead {
            seq,
            t_ms,
            pic,
            payload,
            new: seq != held_seq,
        })
    }
}
