//! Is the host's display still to be trusted?
//!
//! The host shows the alarms and numbers; the MCU decides them.  The host
//! reports what it drew in every heartbeat, and this module judges the
//! report.  The display token alone is not enough (it matches trivially for a
//! blank screen), so a heartbeat passes only if ALL of these hold:
//!
//! 1. the GUI's frame counter is advancing;
//! 2. the alarm list and the numerics the host says it rendered are the
//!    latest sent, or the latest was sent less than `PEER_SILENT_MS` ago
//!    (the host heartbeats about an earlier frame, so a short lag is normal);
//! 3. enough alarms are shown: all of them up to the table's
//!    `min_alarm_slots`, and so at least one whenever any exists;
//! 4. every required numeric is shown;
//! 5. the display token over what was shown equals the MCU's own.
//!
//! Checks 3 to 5 can only be made when the host is on the current content.
//! A lagging heartbeat is therefore TOLERATED, not VERIFIED: it must name
//! the sequence number just before the current one, and the host passes only
//! while a verified heartbeat is less than `DISPLAY_FAIL_MS` old.  Without
//! that, a host could claim to be behind for ever (the numbers change every
//! second) and never have its content checked (final review, 2026-11-17).
//!
//! Failing (or silence) continuously for `PEER_SILENT_MS` marks the display
//! untrusted; for `DISPLAY_FAIL_MS` it is the display-failure technical
//! alarm, which the MCU annunciates on its own speaker and lamps.  Passing
//! continuously for `DISPLAY_FAIL_MS` clears both.
//!
//! At start-up the host needs time to boot, so the alarm is held off for the
//! table's boot grace.  After `ap_reset_after_ms` of display failure the
//! caller is asked to reset the host; the next request waits for a full boot
//! grace plus that time again, and after `max_ap_resets` requests there are
//! no more until the host has recovered.  A host that cannot boot is thus
//! not reset in a loop, and the alarm stays on.

use nxsafe_link::endpoint::{DISPLAY_FAIL_MS, PEER_SILENT_MS};
use nxsafe_link::msg::{AlarmEntry, Heartbeat, NumericEntry};
use nxsafe_link::table::Table;
use nxsafe_link::token::display_token;

/// What the MCU last sent, for comparison with a heartbeat.
#[derive(Clone, Copy)]
pub struct Sent<'a> {
    pub alarm_seq: u32,
    pub alarm_changed_ms: u64,
    pub alarms: &'a [AlarmEntry<'a>],
    pub block_seq: u32,
    pub block_changed_ms: u64,
    pub numerics: &'a [NumericEntry<'a>],
}

pub struct HostWatch {
    last_hb_ms: Option<u64>,
    last_hb_ok: bool,
    /// Last heartbeat whose content was checked against current content.
    last_verified_ms: Option<u64>,
    frame_counter: u32,
    frame_changed_ms: u64,
    fail_since: Option<u64>,
    pass_since: Option<u64>,
    untrusted: bool,
    failure: bool,
    grace_until_ms: u64,
    next_reset_ms: Option<u64>,
    resets: u8,
    ap_reset: bool,
}

fn recent(since_ms: u64, now_ms: u64) -> bool {
    now_ms.saturating_sub(since_ms) < PEER_SILENT_MS
}

impl HostWatch {
    pub fn new(table: &Table, now_ms: u64) -> Self {
        HostWatch {
            last_hb_ms: None,
            last_hb_ok: false,
            last_verified_ms: None,
            frame_counter: 0,
            frame_changed_ms: now_ms,
            fail_since: Some(now_ms),
            pass_since: None,
            untrusted: false,
            failure: false,
            grace_until_ms: now_ms.saturating_add(u64::from(table.clinical.host_boot_grace_ms)),
            next_reset_ms: None,
            resets: 0,
            ap_reset: false,
        }
    }

    /// Judges one heartbeat against what was sent.
    pub fn heartbeat(&mut self, table: &Table, hb: &Heartbeat, sent: &Sent<'_>, now_ms: u64) {
        if self.last_hb_ms.is_none() || hb.frame_counter != self.frame_counter {
            self.frame_counter = hb.frame_counter;
            self.frame_changed_ms = now_ms;
        }
        let frames_ok = recent(self.frame_changed_ms, now_ms);
        let alarms_current = hb.rendered_alarm_seq == sent.alarm_seq;
        let numerics_current = hb.rendered_block_seq == sent.block_seq;
        let one_behind = |rendered: u32, current: u32, changed_ms: u64| {
            rendered == current.wrapping_sub(1) && recent(changed_ms, now_ms)
        };
        let sequences_ok = (alarms_current
            || one_behind(hb.rendered_alarm_seq, sent.alarm_seq, sent.alarm_changed_ms))
            && (numerics_current
                || one_behind(hb.rendered_block_seq, sent.block_seq, sent.block_changed_ms));
        // Content can only be compared when the host is on the same content.
        let verifiable = alarms_current && numerics_current;
        let content_ok = if verifiable {
            let need = sent
                .alarms
                .len()
                .min(usize::from(table.clinical.min_alarm_slots));
            let required_shown = sent.numerics.iter().enumerate().all(|(i, n)| {
                !table.clinical.required_numerics.contains(&n.signal_idx)
                    || (i < 16 && hb.shown_mask & (1 << i) != 0)
            });
            usize::from(hb.alarms_shown) >= need
                && required_shown
                && hb.token
                    == display_token(sent.alarms, hb.alarms_shown, sent.numerics, hb.shown_mask)
        } else {
            true
        };
        self.last_hb_ok = frames_ok && sequences_ok && content_ok;
        if self.last_hb_ok && verifiable {
            self.last_verified_ms = Some(now_ms);
        }
        self.last_hb_ms = Some(now_ms);
    }

    /// `silent_for_ms`: how long the link has heard nothing valid.
    pub fn tick(&mut self, table: &Table, silent_for_ms: u64, now_ms: u64) {
        let heard =
            self.last_hb_ms.is_some_and(|t| recent(t, now_ms)) && silent_for_ms < PEER_SILENT_MS;
        let verified = self
            .last_verified_ms
            .is_some_and(|t| now_ms.saturating_sub(t) < DISPLAY_FAIL_MS);
        let passing = heard && self.last_hb_ok && verified && recent(self.frame_changed_ms, now_ms);
        if passing {
            self.fail_since = None;
            let since = *self.pass_since.get_or_insert(now_ms);
            if now_ms.saturating_sub(since) >= DISPLAY_FAIL_MS {
                self.untrusted = false;
                self.failure = false;
                self.next_reset_ms = None;
                self.resets = 0;
            }
            return;
        }
        self.pass_since = None;
        let since = *self.fail_since.get_or_insert(now_ms);
        let failing_for = now_ms.saturating_sub(since);
        if failing_for >= PEER_SILENT_MS {
            self.untrusted = true;
        }
        let clinical = &table.clinical;
        if failing_for >= DISPLAY_FAIL_MS && now_ms >= self.grace_until_ms && !self.failure {
            self.failure = true;
            self.next_reset_ms = Some(now_ms.saturating_add(u64::from(clinical.ap_reset_after_ms)));
        }
        if self.failure
            && self.resets < clinical.max_ap_resets
            && self.next_reset_ms.is_some_and(|t| now_ms >= t)
        {
            self.ap_reset = true;
            self.resets += 1;
            // The host now needs a full boot before it can be judged again.
            self.next_reset_ms = Some(
                now_ms
                    .saturating_add(u64::from(clinical.host_boot_grace_ms))
                    .saturating_add(u64::from(clinical.ap_reset_after_ms)),
            );
        }
    }

    /// The display may be wrong or stale; not yet an alarm.
    pub fn untrusted(&self) -> bool {
        self.untrusted
    }

    /// The display-failure technical alarm.
    pub fn display_failure(&self) -> bool {
        self.failure
    }

    /// True once per reset request.
    pub fn take_ap_reset(&mut self) -> bool {
        core::mem::take(&mut self.ap_reset)
    }
}
