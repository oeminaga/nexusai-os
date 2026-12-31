//! Repeated refusals of a script as one audit row with a count (2026-12-24).
//!
//! WHY: a refused call costs a script nothing, and each one wrote an audit row.
//! The persisted trail keeps two files of 256 KiB, about 3 300 of these rows
//! each, so a loop over `records.ask`, or over `open()` of a path the sandbox
//! refuses, pushed the older file out within minutes.
//! Now a first refusal has a row of its own, equal ones that follow are counted,
//! and the count is written when the reason was not renewed for a minute, once a
//! minute while it goes on, and when the script ends.
//!
//! One entry is a user, a script and a reason.  What was refused (which path, or
//! which app, right and server: the target) is only a hash.  The first
//! [`TARGETS`] different ones of an entry have a row each.  Past that a script
//! that names another path each time would write a row per call, so one new
//! target a minute has a row, and with the count goes a second one, how many
//! different targets got none: a refusal of a key file behind many harmless ones
//! is at least known to be there.  That number is a lower bound (a bit map of
//! [`BITS`]: two targets can share a bit).  One script runs at a time, so the
//! table has room for all its reasons; should it be full, the oldest entry is
//! written out and its place used again.
//!
//! Only refusals: a row of something that was allowed is never counted.
//!
//! A count waits up to a minute in memory: a power cut loses it.
//! Pure and without a heap: the clock is passed in, the rows go to the caller's
//! function.  `A` is the action of the audit row, also of the count.

pub const SLOTS: usize = 128;
/// Different targets of one entry that have a row each.
pub const TARGETS: usize = 32;
/// Size of the map that counts the further ones.
pub const BITS: usize = 1024;
pub const WINDOW_MS: u64 = 60_000;
/// Most rows of one [`Refusals::note`]: two counts and a first refusal.
pub const ROWS: usize = 3;
/// Name of the row with the number of different targets that have no row, for
/// every reason: it follows the count it belongs to.
pub const MORE_TARGETS: &str = "refused/targets-without-a-row";

macro_rules! counted {
    ($($what:literal,)+) => {
        /// The row name for a count of refusals named `what`.  `None`: not one of
        /// a script's refusals listed here, so each has a row of its own.
        #[must_use]
        pub fn again(what: &str) -> Option<&'static str> {
            match what {
                $($what => Some(concat!($what, "-again")),)+
                _ => None,
            }
        }

        /// How many names there are.
        pub const NAMES: usize = [$($what),+].len();
    };
}

// Audit names are static strings, so the one of a count has to stand somewhere.
// A host test finds a name the callers use and this list lacks.
counted! {
    // The sandbox: a path outside of the app's folder, the memory quota.
    "sandbox: relative path denied",
    "sandbox: path outside /sandbox denied",
    "sandbox: path too short for app scope",
    "sandbox: path app mismatch",
    "sandbox: path app prefix mismatch",
    "sandbox: memory alloc overflow",
    "sandbox: memory quota exceeded",
    // Who keeps SSH while the agent has it closed: a person at the console.
    "firewall/ssh-allow",
    // Files: the path or the operator's access list.
    "fs_stat",
    "fs_mkdir",
    "fs_remove",
    "fs_write_file",
    "fs_write_precheck",
    "fs_append_file",
    "fs_read_file",
    "fs_rename",
    "fs_copy",
    "fs_listdir",
    // A missing capability (`check_or_audit`).
    "ffi_uart_write",
    "ffi_fs_stat",
    "ffi_fs_mkdir",
    "ffi_fs_remove",
    "ffi_fs_write_file",
    "ffi_fs_write_precheck",
    "ffi_fs_append_file",
    "ffi_fs_read_file",
    "ffi_agent_run",
    "ffi_agent_ask",
    "ffi_fs_rename",
    "ffi_fs_copy",
    "ffi_fs_listdir",
    "ffi_sklearn_model_read",
    "ffi_skaccel_model_saved",
    "ffi_audio_listen",
    "wlan_connect",
    "wlan_forget",
    "audit_log",
    "audit_export",
    "ffi_webhook_register",
    "ffi_webhook_unregister",
    "ffi_webhook_send",
    "fhir_build_observation",
    "fhir_build_bundle_raw",
    "hl7_build_oru_r01",
    "dicom_associate_rq",
    "dicom_cecho_rq",
    "ffi_llm_chat",
    "ffi_llm_set_priority",
    "ffi_llm_set_host",
    "ffi_llm_vision_chat",
    "ffi_hw_bus",
    "ffi_hw_bus/tier",
    "ffi_bluetooth",
    "ffi_bluetooth/policy",
    "ffi_bluetooth/manage",
    "speech/python",
    // Models and images.
    "onnx_run_model",
    "onnx_inspect_model",
    "onnx_load_model",
    "onnx_run_handle",
    "onnx_run_model_verbose",
    "nxgraph_probe",
    "nxgraph_run",
    "openvino_read_model",
    "openvino_set_input",
    "sklearn_model_load",
    "stt_listen_py",
    "medimg_create",
    "medimg_free",
    "medimg_ffi_caller_user_id_ignored",
    "grayscale_convert",
    "blur_filter",
    "edge_detection",
    "encrypted_image",
    "image_hash",
    "dicom_file",
    // What needs an Admin, a sign-in or a release.
    "rbac_peer_binding_mismatch",
    "webhook_phi_gate",
    "agent_os_llm_chat",
    "peer_pin_install_denied",
    "peer_pin_revoke_denied",
    "peer_pin_lookup_denied",
    "peer_pin_count_denied",
    "hipaa_set_baa_denied",
    "hipaa_set_mode_denied",
    "server_pin_install_denied",
    "server_pin_revoke_denied",
    "server_pin_count_denied",
    "server_pin_strict_denied",
    // Medical listeners.
    "medstream/mllp/open",
    "medstream/mllp/refused",
    "medstream/mllp/kept-read",
    "medstream/ieee11073/open",
    "medstream/ieee11073/refused",
    "medstream/ieee11073/kept-read",
    "medstream/dicom/open",
    "medstream/dicom/refused",
    "medstream/dicom/kept-read",
    "medstream/fhir/open",
    "medstream/fhir/refused",
    "medstream/fhir/kept-read",
}

#[derive(Clone, Copy, Debug)]
pub struct Refusal<A> {
    pub user: u32,
    pub script: u32,
    pub action: A,
    /// Row of a refusal, and of the count of equal ones after it.
    pub what: &'static str,
    pub again: &'static str,
    /// What was refused, e.g. which app and server.
    pub hash: u32,
}

impl<A: Copy + PartialEq> Refusal<A> {
    fn same(&self, o: &Self) -> bool {
        (self.user, self.script, self.action, self.what) == (o.user, o.script, o.action, o.what)
    }

    fn first(&self) -> Row<A> {
        Row {
            user: self.user,
            action: self.action,
            what: self.what,
            first: true,
            n: self.hash,
        }
    }
}

/// One audit row.  `n` is the refusal's hash, or how many a count stands for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Row<A> {
    pub user: u32,
    pub action: A,
    pub what: &'static str,
    /// Of a refusal, not a count: belongs in the file at once.
    pub first: bool,
    pub n: u32,
}

#[derive(Clone, Copy, Debug)]
struct Slot<A> {
    refusal: Refusal<A>,
    /// Targets that have a row, `known` of them.
    seen: [u32; TARGETS],
    known: usize,
    /// Targets without one since the last count, a bit each.
    others: [u32; BITS / 32],
    /// Equal ones that no row stands for yet.
    more: u32,
    /// When the last count was written, or the entry made.
    at_ms: u64,
    /// When a target last got a row.
    named_ms: u64,
}

impl<A: Copy> Slot<A> {
    /// The next row of the count, `None` when all is written.
    fn count(&mut self, now_ms: u64) -> Option<Row<A>> {
        let others: u32 = self.others.iter().map(|w| w.count_ones()).sum();
        let (what, n) = if self.more > 0 {
            (self.refusal.again, core::mem::take(&mut self.more))
        } else if others > 0 {
            self.others = [0; BITS / 32];
            (MORE_TARGETS, others)
        } else {
            return None;
        };
        self.at_ms = now_ms;
        Some(Row {
            user: self.refusal.user,
            action: self.refusal.action,
            what,
            first: false,
            n,
        })
    }

    /// The next row that is due at `now_ms`.  The second of a count is due with
    /// the first.
    fn due(&mut self, now_ms: u64) -> Option<Row<A>> {
        let half = self.more == 0 && self.others.iter().any(|w| *w != 0);
        if half || now_ms.saturating_sub(self.at_ms) >= WINDOW_MS {
            return self.count(now_ms);
        }
        None
    }

    /// Does this target get a row of its own?
    fn names(&mut self, target: u32, now_ms: u64) -> bool {
        if self.seen[..self.known].contains(&target) {
            return false;
        }
        if self.known < TARGETS {
            self.seen[self.known] = target;
            self.known += 1;
        } else if now_ms.saturating_sub(self.named_ms) < WINDOW_MS {
            let bit = target as usize % BITS;
            self.others[bit / 32] |= 1 << (bit % 32);
            return false;
        }
        self.named_ms = now_ms;
        true
    }
}

#[derive(Debug)]
pub struct Refusals<A>([Option<Slot<A>>; SLOTS]);

impl<A: Copy + PartialEq> Default for Refusals<A> {
    fn default() -> Self {
        Self::new()
    }
}

impl<A: Copy + PartialEq> Refusals<A> {
    #[must_use]
    pub const fn new() -> Self {
        Self([None; SLOTS])
    }

    /// One refusal; writes at most [`ROWS`] rows.
    pub fn note(&mut self, r: Refusal<A>, now_ms: u64, write: &mut impl FnMut(Row<A>)) {
        let is_same = |p: &Option<Slot<A>>| p.as_ref().is_some_and(|s| s.refusal.same(&r));
        if let Some(place) = self.0.iter_mut().find(|p| is_same(p)) {
            while let Some(row) = age(place, now_ms) {
                write(row);
            }
            if let Some(s) = place {
                if s.names(r.hash, now_ms) {
                    write(r.first());
                } else {
                    s.more = s.more.saturating_add(1);
                }
                return;
            }
        }
        // A free place, else the oldest.
        let Some(place) = self
            .0
            .iter_mut()
            .min_by_key(|p| p.as_ref().map_or((false, 0), |s| (true, s.at_ms)))
        else {
            return;
        };
        if let Some(old) = place {
            while let Some(row) = old.count(now_ms) {
                write(row);
            }
        }
        let mut seen = [0; TARGETS];
        seen[0] = r.hash;
        *place = Some(Slot {
            refusal: r,
            seen,
            known: 1,
            others: [0; BITS / 32],
            more: 0,
            at_ms: now_ms,
            named_ms: now_ms,
        });
        write(r.first());
    }

    /// The next row of a count that is a minute old.  Call until `None`: one row
    /// at a time, so that the caller can write each without the lock of the table.
    pub fn due(&mut self, now_ms: u64) -> Option<Row<A>> {
        self.0.iter_mut().find_map(|place| age(place, now_ms))
    }

    /// The script has ended: the next row of its counts.  Call until `None`.
    pub fn end(&mut self) -> Option<Row<A>> {
        self.0.iter_mut().find_map(|place| {
            let row = place.as_mut()?.count(0);
            if row.is_none() {
                *place = None;
            }
            row
        })
    }
}

/// The next row of a count that is a minute old; frees a place that was quiet
/// for one, and the next refusal is a first one again.
fn age<A: Copy>(place: &mut Option<Slot<A>>, now_ms: u64) -> Option<Row<A>> {
    let s = place.as_mut()?;
    let row = s.due(now_ms);
    if row.is_none() && now_ms.saturating_sub(s.at_ms) >= WINDOW_MS {
        *place = None;
    }
    row
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Kind {
        Medical,
        Capability,
    }
    type Row = super::Row<Kind>;
    type Refusal = super::Refusal<Kind>;

    fn refusal(hash: u32) -> Refusal {
        Refusal {
            user: 7,
            script: 52,
            action: Kind::Medical,
            what: "off",
            again: "off-again",
            hash,
        }
    }

    fn row(what: &'static str, n: u32) -> Row {
        Row {
            user: 7,
            action: Kind::Medical,
            what,
            first: !what.ends_with("-again"),
            n,
        }
    }

    /// How many refusals the rows stand for.
    fn stands_for(rows: &[Row]) -> u32 {
        rows.iter().map(|r| if r.first { 1 } else { r.n }).sum()
    }

    #[test]
    fn refusals_in_a_loop_are_two_rows() {
        let (mut r, mut rows) = (Refusals::new(), Vec::new());
        for i in 0..40 {
            r.note(refusal(5), i, &mut |x| rows.push(x));
            assert_eq!(rows, [row("off", 5)], "the first one at once");
        }
        rows.extend(core::iter::from_fn(|| r.end()));
        assert_eq!(rows, [row("off", 5), row("off-again", 39)]);
        rows.extend(core::iter::from_fn(|| r.end()));
        assert_eq!(rows.len(), 2, "counted once");
        r.note(refusal(5), 41, &mut |x| rows.push(x));
        assert_eq!(
            rows.last(),
            Some(&row("off", 5)),
            "the next run starts anew"
        );
    }

    #[test]
    fn single_refusal_has_no_count() {
        let (mut r, mut rows) = (Refusals::new(), Vec::new());
        r.note(refusal(5), 0, &mut |x| rows.push(x));
        rows.extend(core::iter::from_fn(|| r.due(WINDOW_MS)));
        rows.extend(core::iter::from_fn(|| r.end()));
        assert_eq!(rows, [row("off", 5)]);
    }

    #[test]
    fn count_comes_after_a_minute_without_another_call() {
        let (mut r, mut rows) = (Refusals::new(), Vec::new());
        r.note(refusal(5), 10, &mut |x| rows.push(x));
        r.note(refusal(5), 11, &mut |x| rows.push(x));
        rows.extend(core::iter::from_fn(|| r.due(10 + WINDOW_MS - 1)));
        assert_eq!(rows.len(), 1);
        rows.extend(core::iter::from_fn(|| r.due(10 + WINDOW_MS)));
        assert_eq!(rows[1..], [row("off-again", 1)]);
        // Still going on: counted, no second first row.
        r.note(refusal(5), 20 + WINDOW_MS, &mut |x| rows.push(x));
        assert_eq!(rows.len(), 2);
        rows.extend(core::iter::from_fn(|| r.end()));
        assert_eq!(stands_for(&rows), 3);
    }

    #[test]
    fn another_user_script_reason_or_action_has_a_row_of_its_own() {
        let (mut r, mut rows) = (Refusals::new(), Vec::new());
        let a = refusal(1);
        for x in [
            a,
            Refusal { user: 8, ..a },
            Refusal { script: 53, ..a },
            Refusal { what: "right", ..a },
            Refusal {
                action: Kind::Capability,
                ..a
            },
        ] {
            r.note(x, 0, &mut |x| rows.push(x));
        }
        assert_eq!(rows.len(), 5);
    }

    #[test]
    fn two_scripts_are_counted_apart() {
        let (mut r, mut rows) = (Refusals::new(), Vec::new());
        let (a, b) = (
            refusal(5),
            Refusal {
                script: 53,
                ..refusal(5)
            },
        );
        for x in [a, b, a, b, b] {
            r.note(x, 0, &mut |x| rows.push(x));
        }
        assert_eq!(rows, [row("off", 5), row("off", 5)]);
        rows.extend(core::iter::from_fn(|| r.end()));
        assert_eq!(rows[2..], [row("off-again", 1), row("off-again", 2)]);
    }

    #[test]
    fn first_targets_have_a_row_each_and_the_rest_are_two_numbers() {
        let (mut r, mut rows) = (Refusals::new(), Vec::new());
        let n = TARGETS as u32;
        for hash in (0..n + 3).chain([0, n, n + 1]) {
            r.note(refusal(hash), 0, &mut |x| rows.push(x));
        }
        rows.extend(core::iter::from_fn(|| r.end()));
        let first: Vec<_> = (0..n).map(|h| row("off", h)).collect();
        assert_eq!(rows[..TARGETS], first);
        let targets = Row {
            first: false,
            ..row(MORE_TARGETS, 3)
        };
        assert_eq!(rows[TARGETS..], [row("off-again", 6), targets]);
    }

    /// The count of a minute has both numbers at once, the next one starts anew.
    #[test]
    fn a_target_behind_many_harmless_ones_is_known_to_be_there() {
        let (mut r, mut rows) = (Refusals::new(), Vec::new());
        for hash in 0..=TARGETS as u32 {
            r.note(refusal(hash), 0, &mut |x| rows.push(x));
        }
        rows.clear();
        rows.extend(core::iter::from_fn(|| r.due(WINDOW_MS)));
        let of = |rows: &[Row]| rows.iter().map(|x| (x.what, x.n)).collect::<Vec<_>>();
        assert_eq!(of(&rows), [("off-again", 1), (MORE_TARGETS, 1)]);
        // A minute on, a new one has a row again, the one after it has not.
        rows.clear();
        for hash in [900, 901] {
            r.note(refusal(hash), WINDOW_MS + 1, &mut |x| rows.push(x));
        }
        rows.extend(core::iter::from_fn(|| r.end()));
        assert_eq!(
            of(&rows),
            [("off", 900), ("off-again", 1), (MORE_TARGETS, 1)]
        );
    }

    #[test]
    fn many_server_names_hide_neither_user_nor_reason() {
        let (mut r, mut rows) = (Refusals::new(), Vec::new());
        // Five minutes, each call with a name of its own.
        for i in 0..500_000 {
            r.note(
                refusal(i),
                u64::from(i) * 5 * WINDOW_MS / 500_000,
                &mut |x| {
                    rows.push(x);
                },
            );
        }
        rows.extend(core::iter::from_fn(|| r.end()));
        assert_eq!(rows[0], row("off", 0));
        assert!(rows.iter().all(|x| x.user == 7));
        let (targets, rows): (Vec<Row>, Vec<Row>) =
            rows.into_iter().partition(|x| x.what == MORE_TARGETS);
        assert_eq!(targets.len(), 5);
        assert!(targets.iter().all(|x| x.n == BITS as u32), "many");
        assert_eq!(stands_for(&rows), 500_000);
        assert!(rows.len() <= TARGETS + 10, "{} rows", rows.len());
    }

    #[test]
    fn capability_refusal_keeps_its_action_in_the_count() {
        let (mut r, mut rows) = (Refusals::new(), Vec::new());
        let a = Refusal {
            action: Kind::Capability,
            ..refusal(5)
        };
        for _ in 0..40 {
            r.note(a, 0, &mut |x| rows.push(x));
        }
        rows.extend(core::iter::from_fn(|| r.end()));
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|x| x.action == Kind::Capability));
        assert_eq!(rows[1].n, 39);
    }

    #[test]
    fn full_table_writes_the_oldest_out() {
        let (mut r, mut rows) = (Refusals::new(), Vec::new());
        let by = |user| Refusal { user, ..refusal(5) };
        for user in 0..SLOTS as u32 {
            r.note(by(user), u64::from(user), &mut |x| rows.push(x));
        }
        let now = SLOTS as u64;
        r.note(by(0), now, &mut |x| rows.push(x));
        rows.clear();
        r.note(by(1_000), now + 1, &mut |x| rows.push(x));
        let users: Vec<_> = rows.iter().map(|x| (x.user, x.what, x.n)).collect();
        assert_eq!(users, [(0, "off-again", 1), (1_000, "off", 5)]);
    }

    /// The caller's buffer has room for what one call writes.
    #[test]
    fn one_call_writes_few_rows() {
        let mut r = Refusals::new();
        for i in 0..20_000u32 {
            let mut n = 0;
            let x = Refusal {
                user: i % 300,
                ..refusal(i % 977)
            };
            r.note(x, u64::from(i) * 977, &mut |_| n += 1);
            assert!(n <= ROWS, "{n}");
        }
    }

    #[test]
    fn a_count_is_named_after_its_refusal() {
        assert_eq!(again("fs_read_file"), Some("fs_read_file-again"));
        assert_eq!(again("sshd"), None);
        assert!(NAMES <= SLOTS, "a script can meet every reason: {NAMES}");
    }

    #[test]
    fn clock_that_goes_back_loses_nothing() {
        let (mut r, mut rows) = (Refusals::new(), Vec::new());
        for now in [90_000, 10, 200_000, 0] {
            r.note(refusal(5), now, &mut |x| rows.push(x));
        }
        rows.extend(core::iter::from_fn(|| r.end()));
        assert_eq!(stands_for(&rows), 4);
    }
}
