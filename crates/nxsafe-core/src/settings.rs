//! The authoritative alarm settings, and the only way to change them.
//!
//! A host can only PROPOSE (`SettingsPropose`).  The core validates the
//! proposal against the table's hard bounds, shows each value on the trusted
//! display, and applies it when the hardware CONFIRM key is pressed after
//! every value has been shown and before the proposal expires.  A host that
//! is compromised can therefore stage a change, but cannot apply one, and
//! cannot make the operator confirm a value other than the one shown on a
//! display it does not control (spec, parent design section 5.3).
//!
//! Storage is two copies.  A write always goes to the OLDER copy, so a power
//! cut mid-write leaves the newer one intact; at start-up the newest valid
//! copy wins.  This is what makes IEC 60601-1-8's "settings restored after a
//! power loss of 30 s or less" hold, and why a host update cannot reset alarm
//! limits (a recalled failure class): the host never holds them.
//!
//! Slot layout, little-endian: magic `NXS1`, `seq u32`, the first 8 bytes of
//! the table digest, `rev u32`, `units[8]`, 32 limit records of
//! `lo i32, hi i32, flags u8` (bit 0 enabled, bit 1 has-lo, bit 2 has-hi),
//! CRC-32C in the last 4 bytes.

use crate::conditions::{LimitValue, LimitValues};
use crate::storage::{Storage, SLOT_LEN};
use crate::{MAX_LIMITS, MAX_QUANTITIES};
use nxsafe_link::crc::crc32c;
use nxsafe_link::msg::*;
use nxsafe_link::table::{Kind, Priority, Table};
use nxsafe_link::text::{display_safe, fmt_x10};

/// How long each staged value stays on the trusted display.
pub const CONFIRM_PAGE_MS: u64 = 2000;
/// Most entries one proposal may carry (`msg::MAX_SETTINGS_PROPOSE`).
pub const MAX_STAGED: usize = 32;

const MAGIC: [u8; 4] = *b"NXS1";
const FLAG_ENABLED: u8 = 1;
const FLAG_LO: u8 = 2;
const FLAG_HI: u8 = 4;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Values {
    limits: LimitValues,
    units: [u8; MAX_QUANTITIES],
}

#[derive(Clone, Copy)]
struct Pending {
    proposal_id: u32,
    started_ms: u64,
    deadline_ms: u64,
    entries: [SettingEntry; MAX_STAGED],
    len: usize,
    candidate: Values,
    page: usize,
    all_shown: bool,
}

pub struct Settings {
    values: Values,
    rev: u32,
    slot_seq: u32,
    /// Slot holding the current settings, if any.
    current_slot: Option<u8>,
    pending: Option<Pending>,
    /// One-shot result of the last proposal: (staged code, id, reason).
    outcome: Option<(u8, u32, u8)>,
    echo_due: bool,
    /// The last settings write did not read back.
    storage_failed: bool,
}

struct Parsed {
    seq: u32,
    rev: u32,
    values: Values,
}

fn le_u32(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        <[u8; 4]>::try_from(bytes.get(at..at + 4)?).ok()?,
    ))
}

fn le_i32(bytes: &[u8], at: usize) -> Option<i32> {
    Some(i32::from_le_bytes(
        <[u8; 4]>::try_from(bytes.get(at..at + 4)?).ok()?,
    ))
}

fn put(out: &mut [u8], at: usize, bytes: &[u8]) {
    if let Some(dst) = out.get_mut(at..at + bytes.len()) {
        dst.copy_from_slice(bytes);
    }
}

const HEADER: usize = 4 + 4 + 8 + 4 + MAX_QUANTITIES; // 28
const LIMIT_REC: usize = 9;
const CRC_AT: usize = SLOT_LEN - 4;

fn parse(table: &Table, slot: &[u8; SLOT_LEN]) -> Option<Parsed> {
    if slot.get(..4)? != MAGIC || slot.get(8..16)? != table.digest.get(..8)? {
        return None;
    }
    if crc32c(&[slot.get(..CRC_AT)?]) != le_u32(slot, CRC_AT)? {
        return None;
    }
    let mut values = Values {
        limits: LimitValues::from_table(table),
        units: [0; MAX_QUANTITIES],
    };
    for (q, unit) in values.units.iter_mut().enumerate() {
        let stored = *slot.get(20 + q)?;
        // An alternative the table no longer has falls back to the base unit.
        let known = table
            .quantities
            .get(q)
            .is_some_and(|d| usize::from(stored) <= d.alts.len());
        *unit = if known { stored } else { 0 };
    }
    // The checksum is not a secret and the digest prefix is public, so a
    // record is only as trustworthy as its contents: every stored limit must
    // be one a proposal could have produced (same sides as the table, within
    // the hard bounds, not disabled unless that is allowed, not crossed).
    // Anything else is a corrupt record, never settings (final review).
    for (k, def) in table
        .signals
        .iter()
        .flat_map(|s| s.limits.iter())
        .take(values.limits.len())
        .enumerate()
    {
        let at = HEADER + k * LIMIT_REC;
        let flags = *slot.get(at + 8)?;
        let v = LimitValue {
            lo_x10: (flags & FLAG_LO != 0).then_some(le_i32(slot, at)?),
            hi_x10: (flags & FLAG_HI != 0).then_some(le_i32(slot, at + 4)?),
            enabled: flags & FLAG_ENABLED != 0,
        };
        let h = &def.hard;
        let lo_ok = match (v.lo_x10, def.lo_x10) {
            (Some(lo), Some(_)) => (h.lo_min_x10..=h.lo_max_x10).contains(&lo),
            (None, None) => true,
            _ => false,
        };
        let hi_ok = match (v.hi_x10, def.hi_x10) {
            (Some(hi), Some(_)) => (h.hi_min_x10..=h.hi_max_x10).contains(&hi),
            (None, None) => true,
            _ => false,
        };
        let crossed = matches!((v.lo_x10, v.hi_x10), (Some(lo), Some(hi)) if lo >= hi);
        if !lo_ok || !hi_ok || crossed || (!v.enabled && !h.can_disable) {
            return None;
        }
        values.limits.set(k, v);
    }
    Some(Parsed {
        seq: le_u32(slot, 4)?,
        rev: le_u32(slot, 16)?,
        values,
    })
}

fn serialise(table: &Table, seq: u32, rev: u32, values: &Values) -> [u8; SLOT_LEN] {
    let mut out = [0u8; SLOT_LEN];
    put(&mut out, 0, &MAGIC);
    put(&mut out, 4, &seq.to_le_bytes());
    put(&mut out, 8, table.digest.get(..8).unwrap_or(&[0; 8]));
    put(&mut out, 16, &rev.to_le_bytes());
    put(&mut out, 20, &values.units);
    for k in 0..values.limits.len().min(MAX_LIMITS) {
        let Some(v) = values.limits.get(k) else {
            continue;
        };
        let at = HEADER + k * LIMIT_REC;
        put(&mut out, at, &v.lo_x10.unwrap_or(0).to_le_bytes());
        put(&mut out, at + 4, &v.hi_x10.unwrap_or(0).to_le_bytes());
        let flags = if v.enabled { FLAG_ENABLED } else { 0 }
            | if v.lo_x10.is_some() { FLAG_LO } else { 0 }
            | if v.hi_x10.is_some() { FLAG_HI } else { 0 };
        put(&mut out, at + 8, &[flags]);
    }
    let crc = crc32c(&[out.get(..CRC_AT).unwrap_or(&[])]);
    put(&mut out, CRC_AT, &crc.to_le_bytes());
    out
}

/// Flattened index of the first limit of `signal_idx`.
fn first_limit(table: &Table, signal_idx: u16) -> usize {
    table
        .signals
        .iter()
        .take(usize::from(signal_idx))
        .map(|s| s.limits.len())
        .sum()
}

/// Applies one entry to `values`; the error is a `REJECT_*` reason.
fn apply_entry(table: &Table, values: &mut Values, e: &SettingEntry) -> Result<(), u8> {
    if e.signal_idx == SETTING_UNIT {
        let q = usize::from(e.part);
        let def = table.quantities.get(q).ok_or(REJECT_UNKNOWN)?;
        let alt = usize::try_from(e.value).map_err(|_| REJECT_UNKNOWN)?;
        if alt > def.alts.len() {
            return Err(REJECT_UNKNOWN);
        }
        let unit = values.units.get_mut(q).ok_or(REJECT_UNKNOWN)?;
        *unit = u8::try_from(alt).map_err(|_| REJECT_UNKNOWN)?;
        return Ok(());
    }
    if e.signal_idx == SETTING_GLOBAL {
        return Err(match e.field {
            GLOBAL_PAUSE_DURATION_S | GLOBAL_MIN_VOLUME => REJECT_NOT_ADJUSTABLE,
            _ => REJECT_UNKNOWN,
        });
    }
    let def = table.signal(e.signal_idx).ok_or(REJECT_UNKNOWN)?;
    let part_ok = match def.kind {
        Kind::Numeric => e.part == PART_NONE,
        Kind::Group => usize::from(e.part) < def.parts.len(),
        Kind::Wave => false,
    };
    if !part_ok {
        return Err(REJECT_UNKNOWN);
    }
    let base = first_limit(table, e.signal_idx);
    match e.field {
        FIELD_DELAY_S => Err(REJECT_NOT_ADJUSTABLE),
        FIELD_ENABLED => {
            let enabled = match e.value {
                0 => false,
                1 => true,
                _ => return Err(REJECT_MALFORMED),
            };
            let mut found = false;
            for (l, limit) in def.limits.iter().enumerate() {
                if limit.part != e.part {
                    continue;
                }
                found = true;
                if !enabled && !limit.hard.can_disable {
                    return Err(REJECT_OUT_OF_BOUNDS);
                }
                let mut v = values.limits.get(base + l).ok_or(REJECT_UNKNOWN)?;
                v.enabled = enabled;
                values.limits.set(base + l, v);
            }
            if found {
                Ok(())
            } else {
                Err(REJECT_UNKNOWN)
            }
        }
        FIELD_LO_MEDIUM | FIELD_HI_MEDIUM | FIELD_LO_HIGH | FIELD_HI_HIGH => {
            let high = matches!(e.field, FIELD_LO_HIGH | FIELD_HI_HIGH);
            let low_side = matches!(e.field, FIELD_LO_MEDIUM | FIELD_LO_HIGH);
            let (l, limit) = def
                .limits
                .iter()
                .enumerate()
                .find(|(_, x)| x.part == e.part && (x.prio == Priority::High) == high)
                .ok_or(REJECT_UNKNOWN)?;
            let (default, min, max) = if low_side {
                (limit.lo_x10, limit.hard.lo_min_x10, limit.hard.lo_max_x10)
            } else {
                (limit.hi_x10, limit.hard.hi_min_x10, limit.hard.hi_max_x10)
            };
            let default = default.ok_or(REJECT_UNKNOWN)?; // the limit has no such side
            if min == max {
                // Fixed (no hard bounds in the catalog yet): only the value
                // already in force is acceptable.
                if e.value != default {
                    return Err(REJECT_NOT_ADJUSTABLE);
                }
            } else if !(min..=max).contains(&e.value) {
                return Err(REJECT_OUT_OF_BOUNDS);
            }
            let mut v = values.limits.get(base + l).ok_or(REJECT_UNKNOWN)?;
            if low_side {
                v.lo_x10 = Some(e.value);
            } else {
                v.hi_x10 = Some(e.value);
            }
            values.limits.set(base + l, v);
            Ok(())
        }
        _ => Err(REJECT_UNKNOWN),
    }
}

fn blank(slot: &[u8; SLOT_LEN]) -> bool {
    slot.iter().all(|b| *b == 0xFF) || slot.iter().all(|b| *b == 0)
}

impl Settings {
    /// Loads the newest valid copy, or the table defaults.  The flag is true
    /// when stored settings existed but none was usable (corrupt, or written
    /// for another table): the caller raises the settings-storage alarm,
    /// because limits silently back at defaults is a hazard.
    pub fn load<S: Storage>(table: &Table, storage: &mut S) -> (Self, bool) {
        let mut best: Option<(u8, Parsed)> = None;
        let mut had_data = false;
        for slot_no in 0..2u8 {
            let mut slot = [0u8; SLOT_LEN];
            if !storage.read_slot(slot_no, &mut slot) {
                continue;
            }
            match parse(table, &slot) {
                Some(p) => {
                    if best.as_ref().is_none_or(|(_, b)| p.seq > b.seq) {
                        best = Some((slot_no, p));
                    }
                }
                None => had_data |= !blank(&slot),
            }
        }
        let bad = best.is_none() && had_data;
        let (current_slot, slot_seq, rev, values) = match best {
            Some((n, p)) => (Some(n), p.seq, p.rev, p.values),
            None => (
                None,
                0,
                0,
                Values {
                    limits: LimitValues::from_table(table),
                    units: [0; MAX_QUANTITIES],
                },
            ),
        };
        (
            Settings {
                values,
                rev,
                slot_seq,
                current_slot,
                pending: None,
                outcome: None,
                echo_due: false,
                storage_failed: false,
            },
            bad,
        )
    }

    pub fn limits(&self) -> &LimitValues {
        &self.values.limits
    }

    /// Chosen unit alternative of a quantity: 0 is the base unit, `n` is
    /// alternative `n - 1`.
    pub fn unit(&self, quantity: u8) -> u8 {
        self.values
            .units
            .get(usize::from(quantity))
            .copied()
            .unwrap_or(0)
    }

    pub fn rev(&self) -> u32 {
        self.rev
    }

    pub fn pending(&self) -> bool {
        self.pending.is_some()
    }

    /// Stages a proposal.  Returns `STAGED_PENDING` or `STAGED_REJECTED`.
    pub fn propose(
        &mut self,
        table: &Table,
        proposal_id: u32,
        entries: &[SettingEntry],
        now_ms: u64,
    ) -> u8 {
        self.echo_due = true;
        let reject = |s: &mut Self, reason: u8| {
            s.outcome = Some((STAGED_REJECTED, proposal_id, reason));
            STAGED_REJECTED
        };
        if entries.is_empty() || entries.len() > MAX_STAGED {
            return reject(self, REJECT_MALFORMED);
        }
        if self.pending.is_some() {
            return reject(self, REJECT_PENDING);
        }
        let mut candidate = self.values;
        for e in entries {
            if let Err(reason) = apply_entry(table, &mut candidate, e) {
                return reject(self, reason);
            }
        }
        for k in 0..candidate.limits.len() {
            if let Some(LimitValue {
                lo_x10: Some(lo),
                hi_x10: Some(hi),
                ..
            }) = candidate.limits.get(k)
            {
                if lo >= hi {
                    return reject(self, REJECT_OUT_OF_BOUNDS);
                }
            }
        }
        // What the operator confirms is the trusted-display line.  A line
        // that does not fit would be cut, possibly through the value itself,
        // so such a proposal is refused rather than shown incomplete.
        for (page, e) in entries.iter().enumerate() {
            let mut line = [0u8; 32];
            match render_line(table, e, page, entries.len(), &mut line) {
                Some((_, false)) => {}
                _ => return reject(self, REJECT_MALFORMED),
            }
        }
        let mut stored = [SettingEntry {
            signal_idx: 0,
            part: 0,
            field: 0,
            value: 0,
        }; MAX_STAGED];
        for (dst, src) in stored.iter_mut().zip(entries) {
            *dst = *src;
        }
        let pages_ms = (entries.len() as u64).saturating_mul(CONFIRM_PAGE_MS);
        let timeout_ms = u64::from(table.clinical.confirm_timeout_s).saturating_mul(1000);
        self.pending = Some(Pending {
            proposal_id,
            started_ms: now_ms,
            deadline_ms: now_ms.saturating_add(pages_ms).saturating_add(timeout_ms),
            entries: stored,
            len: entries.len(),
            candidate,
            page: 0,
            all_shown: false,
        });
        self.outcome = None;
        STAGED_PENDING
    }

    /// Advances the trusted-display paging and expires a stale proposal.
    pub fn tick(&mut self, _table: &Table, now_ms: u64) {
        let Some(p) = self.pending.as_mut() else {
            return;
        };
        if now_ms >= p.deadline_ms {
            self.outcome = Some((STAGED_TIMED_OUT, p.proposal_id, 0));
            self.pending = None;
            self.echo_due = true;
            return;
        }
        let pages = p.len.max(1) as u64;
        let elapsed_pages = now_ms.saturating_sub(p.started_ms) / CONFIRM_PAGE_MS;
        p.all_shown |= elapsed_pages >= pages;
        p.page = usize::try_from(elapsed_pages % pages).unwrap_or(0);
    }

    /// The hardware CONFIRM key.  Applies the staged proposal only if every
    /// value has been on the trusted display and the proposal has not
    /// expired.  Returns whether settings changed.
    pub fn confirm_key<S: Storage>(&mut self, table: &Table, storage: &mut S, now_ms: u64) -> bool {
        self.tick(table, now_ms);
        let Some(p) = self.pending else {
            return false;
        };
        if !p.all_shown {
            return false;
        }
        // Always the copy that does NOT hold the settings in force.
        let target = match self.current_slot {
            Some(0) => 1,
            _ => 0,
        };
        let (rev, seq) = (self.rev.wrapping_add(1), self.slot_seq.wrapping_add(1));
        let record = serialise(table, seq, rev, &p.candidate);
        storage.write_slot(target, &record);
        // Believe the write only if it reads back.  A write that did not take
        // must not become the settings in force (they would silently revert
        // at the next start) and must not move `current_slot` (the next write
        // would then overwrite the only good copy).
        let mut check = [0u8; SLOT_LEN];
        let stored = storage.read_slot(target, &mut check) && check == record;
        self.pending = None;
        self.echo_due = true;
        if !stored {
            self.storage_failed = true;
            self.outcome = Some((STAGED_REJECTED, p.proposal_id, REJECT_STORAGE));
            return false;
        }
        self.storage_failed = false;
        self.values = p.candidate;
        self.rev = rev;
        self.slot_seq = seq;
        self.current_slot = Some(target);
        self.outcome = Some((STAGED_APPLIED, p.proposal_id, 0));
        true
    }

    /// The last settings write did not read back: the settings in force are
    /// still the stored ones, and the caller raises the storage alarm.
    pub fn storage_failed(&self) -> bool {
        self.storage_failed
    }

    /// The current trusted-display page of a pending proposal, e.g.
    /// `1/2 HR HI 130 bpm`.  This text, not the host's screen, is what the
    /// operator confirms.  Limit values are in the catalog's base unit.
    pub fn staged_line<'a>(&self, table: &Table, out: &'a mut [u8; 32]) -> Option<&'a str> {
        let p = self.pending.as_ref()?;
        let (len, _) = render_line(table, p.entries.get(p.page)?, p.page, p.len, out)?;
        core::str::from_utf8(out.get(..len)?).ok()
    }

    /// Asks for an echo of the settings in force (a new link session).
    pub fn request_echo(&mut self) {
        self.echo_due = true;
    }

    /// Whether a `SettingsEcho` is due; reading clears the flag.
    pub fn take_echo(&mut self) -> bool {
        core::mem::take(&mut self.echo_due)
    }

    /// Head of the next echo.  The result of the last proposal (applied,
    /// rejected, timed out) is reported once; after that the head says
    /// whether a proposal is pending.
    pub fn echo_head(&mut self) -> SettingsEchoHead {
        let (staged, proposal_id, reject_reason) = match (self.outcome.take(), self.pending) {
            (Some(o), _) => o,
            (None, Some(p)) => (STAGED_PENDING, p.proposal_id, 0),
            (None, None) => (STAGED_NONE, 0, 0),
        };
        SettingsEchoHead {
            settings_rev: self.rev,
            staged,
            proposal_id,
            reject_reason,
            page: 0,
            pages: 1,
        }
    }

    /// Every setting in force, as wire entries; returns how many.
    pub fn echo_entries(&self, table: &Table, out: &mut [SettingEntry; 128]) -> usize {
        let mut n = 0usize;
        let mut push = |e: SettingEntry| {
            if let Some(slot) = out.get_mut(n) {
                *slot = e;
                n += 1;
            }
        };
        let mut k = 0usize;
        for (s, def) in table.signals.iter().enumerate() {
            let Ok(signal_idx) = u16::try_from(s) else {
                break;
            };
            for (l, limit) in def.limits.iter().enumerate() {
                let value = self.values.limits.get(k);
                k += 1;
                let Some(v) = value else {
                    continue;
                };
                let high = limit.prio == Priority::High;
                let entry = |field: u8, value: i32| SettingEntry {
                    signal_idx,
                    part: limit.part,
                    field,
                    value,
                };
                if let Some(lo) = v.lo_x10 {
                    push(entry(
                        if high { FIELD_LO_HIGH } else { FIELD_LO_MEDIUM },
                        lo,
                    ));
                }
                if let Some(hi) = v.hi_x10 {
                    push(entry(
                        if high { FIELD_HI_HIGH } else { FIELD_HI_MEDIUM },
                        hi,
                    ));
                }
                // One enabled flag per (signal, part): the first limit of the part.
                let first_of_part = !def
                    .limits
                    .iter()
                    .take(l)
                    .any(|earlier| earlier.part == limit.part);
                if first_of_part {
                    push(entry(FIELD_ENABLED, i32::from(v.enabled)));
                }
            }
        }
        for q in 0..table.quantities.len().min(MAX_QUANTITIES) {
            push(SettingEntry {
                signal_idx: SETTING_UNIT,
                part: u8::try_from(q).unwrap_or(0),
                field: 0,
                value: i32::from(self.unit(u8::try_from(q).unwrap_or(0))),
            });
        }
        n
    }
}

/// Renders one staged entry as its trusted-display line.  Returns the length
/// and whether the text had to be cut; `None` if the entry names something
/// the table does not have.
fn render_line(
    table: &Table,
    e: &SettingEntry,
    page: usize,
    pages: usize,
    out: &mut [u8; 32],
) -> Option<(usize, bool)> {
    let mut w = Line {
        out,
        len: 0,
        cut: false,
    };
    let mut num = [0u8; 16];
    w.push(fmt_x10(
        i32::try_from(page + 1).unwrap_or(0) * 10,
        0,
        &mut num,
    ));
    w.push("/");
    w.push(fmt_x10(i32::try_from(pages).unwrap_or(0) * 10, 0, &mut num));
    w.push(" ");
    if e.signal_idx == SETTING_UNIT {
        let q = table.quantities.get(usize::from(e.part))?;
        w.push(q.name);
        w.push(" ");
        let alt = usize::try_from(e.value).ok()?;
        w.push(match alt.checked_sub(1) {
            None => q.base,
            Some(i) => q.alts.get(i)?.label,
        });
    } else {
        let def = table.signal(e.signal_idx)?;
        w.push(def.label);
        if let Some(part) = def.parts.get(usize::from(e.part)) {
            w.push(" ");
            w.push(part);
        }
        match e.field {
            FIELD_ENABLED => w.push(if e.value == 0 {
                " alarm OFF"
            } else {
                " alarm ON"
            }),
            _ => {
                w.push(match e.field {
                    FIELD_LO_MEDIUM => " LO ",
                    FIELD_HI_MEDIUM => " HI ",
                    FIELD_LO_HIGH => " LO! ",
                    _ => " HI! ",
                });
                w.push(fmt_x10(e.value, def.digits, &mut num));
                w.push(" ");
                let mut unit = [0u8; 16];
                w.push(display_safe(def.unit, &mut unit));
            }
        }
    }
    Some((w.len, w.cut))
}

/// Appends whole characters while they fit, and remembers if one did not.
struct Line<'a> {
    out: &'a mut [u8; 32],
    len: usize,
    cut: bool,
}

impl Line<'_> {
    fn push(&mut self, s: &str) {
        for c in s.chars() {
            let mut utf8 = [0u8; 4];
            let bytes = c.encode_utf8(&mut utf8).as_bytes();
            let end = self.len + bytes.len();
            match self.out.get_mut(self.len..end) {
                Some(dst) => {
                    dst.copy_from_slice(bytes);
                    self.len = end;
                }
                None => {
                    self.cut = true;
                    return;
                }
            }
        }
    }
}
