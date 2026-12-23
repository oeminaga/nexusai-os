//! What the device keeps of received HL7 v2 messages (2026-12-12).  Pure
//! leaf over `hl7_msg`: no clock (every call takes `now_ms`), no I/O, no
//! lock; the listener (`mllpd`) owns the one instance.
//!
//! "Processing" on this device means exactly this and no more:
//!
//!   - a CENSUS: who is in which location, moved by ADT events;
//!   - the most recent ORDERS (one row per ORC);
//!   - the most recent RESULTS (one row per OBX);
//!   - since 2026-12-23 the EXAMS a modality reports over DICOM
//!     (`dicom_mpps`), kept here so that an order can be shown with them.
//!
//! Why it is shaped this way:
//!
//! - RAM ONLY.  Nothing here is written to EFS2, the audit chain, the
//!   interaction log or the console log.  The census is a copy of what an
//!   ADT system said; after a reboot that system is the source again, and a
//!   stale census read back from disk would be worse than an empty one.
//! - A VIEW, NOT A MEASUREMENT.  A received result is a line of text from
//!   another system.  It is never published on `vitals_bus`, never
//!   limit-checked and never alarms (the "Sensor sources" rule, one step
//!   further: these rows do not reach a monitor screen at all).
//! - Bounded.  The census holds [`CENSUS_MAX`] locations and, when full,
//!   lets go of the location that was updated longest ago (counted, and the
//!   count is shown).  The two rings drop their oldest row.
//! - Records are zeroed when dropped (`hl7_msg::Txt`).

extern crate alloc;
use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;

use super::hl7_msg::{
    Adt, AdtEvent, Coded, Obx, Order, OrderKind, OrderMsg, Patient, PatientId, ResultMsg, Source,
    Specimen, Txt, Typed, Visit, ID_MAX,
};

// Four times larger since 2026-12-23 (64 / 64 / 256 before): five
// result messages could push every earlier result out.  Records take heap only
// as they arrive; `full_store_heap_is_bounded` holds the total under 4 MiB.
/// Locations in the census.
pub const CENSUS_MAX: usize = 256;
/// Rows in the order ring (one per ORC).
pub const ORDERS_MAX: usize = 256;
/// Rows in the result ring (one per OBX).
pub const RESULTS_MAX: usize = 1024;

/// Discharged stays kept (2026-12-22): a discharge used to erase the stay,
/// so its end and disposition could never be read over FHIR.
pub const LEFT_MAX: usize = 128;
/// Specimens kept (one per report that names one).
pub const SPECIMENS_MAX: usize = 256;

/// Exams reported by modalities (DICOM MPPS, 2026-12-23).
pub const EXAMS_MAX: usize = 256;

/// Recently applied messages remembered for duplicate detection.
pub const SEEN_MAX: usize = 32;
/// Bytes of each key part (`hl7::HL7_MAX_MSH_FIELD`: an MSH field that
/// parsed is never longer).
pub const KEY_PART_MAX: usize = 64;

/// Bytes of the sender's verified client-certificate fingerprint (SHA-256).
pub const KEY_PEER_LEN: usize = 32;

/// Who sent a message and what they called it: the sender's verified client
/// certificate, then MSH-3, MSH-4, MSH-10.  The certificate is part of the
/// key because MSH fields are whatever the sender writes: without it one
/// admitted client could send a message under another system's MSH-3/4/10
/// first and have that system's real message dropped as a repeat (security
/// review 2026-12-12).  A
/// sender that lost our ACK sends the same message again under the same
/// control id (HL7 original mode); applying it twice would show every order
/// and result of that message twice.  Compared only — never shown, never
/// logged; zeroed on drop like every `Txt`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MsgKey {
    peer: [u8; KEY_PEER_LEN],
    app: Txt<KEY_PART_MAX>,
    facility: Txt<KEY_PART_MAX>,
    control_id: Txt<KEY_PART_MAX>,
}

impl MsgKey {
    /// `None` when MSH-10 is empty (such a message is never treated as a
    /// duplicate: nothing tells two of them apart) or a part does not fit.
    #[must_use]
    pub fn new(
        peer: &[u8; KEY_PEER_LEN],
        app: &[u8],
        facility: &[u8],
        control_id: &[u8],
    ) -> Option<Self> {
        if control_id.is_empty() {
            return None;
        }
        Some(Self {
            peer: *peer,
            app: Txt::from_raw(app)?,
            facility: Txt::from_raw(facility)?,
            control_id: Txt::from_raw(control_id)?,
        })
    }
}

/// One occupied location.
#[derive(Debug)]
pub struct Bed {
    pub visit: Visit,
    pub patient: Patient,
    /// The event that put or last touched the patient here.
    pub last_event: AdtEvent,
    /// EVN-2 of that event (sender's clock; may be empty).
    pub event_time: Txt<{ super::hl7_msg::TS_MAX }>,
    /// Device monotonic time of that event.
    pub updated_ms: u64,
    /// Sender of that event.
    pub source: Source,
    /// Other facilities whose earlier messages said part of `visit`.
    pub earlier: Vec<Source>,
}

/// Most facilities [`Bed::earlier`] names.
pub const EARLIER_MAX: usize = 4;

/// Who else spoke for a stay that takes something over from `was`.  `None`
/// when they are too many to name: then nothing may be taken over.
fn earlier_of(was: &Bed, now: &Source) -> Option<Vec<Source>> {
    let same = |a: &Source, b: &Source| a.facility == b.facility && a.oid == b.oid;
    let mut out: Vec<Source> = Vec::new();
    for x in was.earlier.iter().chain(core::iter::once(&was.source)) {
        if !same(x, now) && !out.iter().any(|o| same(o, x)) {
            if out.len() >= EARLIER_MAX || out.try_reserve(1).is_err() {
                return None;
            }
            out.push(x.clone());
        }
    }
    Some(out)
}

/// Both messages name a visit, and not the same one.
fn other_visit(a: &Visit, b: &Visit) -> bool {
    !a.visit_number.is_empty() && !b.visit_number.is_empty() && a.visit_number != b.visit_number
}

/// The same stay of one patient.  Without a visit number the place decides,
/// as it does for the Encounter id.
fn same_stay(a: &Visit, b: &Visit) -> bool {
    a.visit_number == b.visit_number && (!a.visit_number.is_empty() || same_place(a, b))
}

/// The specimen of one report.
#[derive(Debug)]
pub struct SpecimenRow {
    /// From the same count as [`OrderRow::seq`].
    pub seq: u64,
    pub patient: Option<PatientId>,
    pub specimen: Specimen,
}

#[derive(Debug)]
pub struct OrderRow {
    /// Number of this row since boot (never reused): the FHIR endpoint's
    /// logical id for the row, so a client's reference stays the same row
    /// while the ring moves under it.
    pub seq: u64,
    pub kind: OrderKind,
    /// First PID-3 identifier, when the message carried a PID.
    pub patient: Option<PatientId>,
    pub order: Order,
    pub received_ms: u64,
    pub source: Source,
}

/// One order whatever its messages: the patient identifier with the placer
/// number, else the filler number.
///
/// Equal keys are the strict form, for showing an exam beside an order: two
/// hospitals may use the same patient and order numbers, and an exam beside
/// the wrong patient is worse than none (review 2026-12-23).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OrderKey {
    patient: Txt<ID_MAX>,
    /// Assigning authority of the patient identifier; may be empty.
    authority: Txt<{ super::hl7_msg::AUTH_MAX }>,
    number: Txt<ID_MAX>,
    placer: bool,
}

impl OrderKey {
    /// A later message of the same order as far as one can tell: it may name
    /// no authority, but not another one.
    #[must_use]
    pub fn same_order(&self, o: &Self) -> bool {
        self.patient == o.patient
            && self.number == o.number
            && (self.authority == o.authority
                || self.authority.is_empty()
                || o.authority.is_empty())
    }
}

impl OrderRow {
    /// `None` for an order without a patient or a number.
    #[must_use]
    pub fn key(&self) -> Option<OrderKey> {
        let id = self.patient.as_ref()?;
        let placer = !self.order.placer.is_empty();
        let number = if placer {
            &self.order.placer
        } else {
            &self.order.filler
        };
        (!id.id.is_empty() && !number.is_empty()).then(|| OrderKey {
            patient: id.id.clone(),
            authority: id.authority.clone(),
            number: number.clone(),
            placer,
        })
    }
}

/// How an exam stands, as its modality said.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExamState {
    InProgress,
    Completed,
    Discontinued,
}

impl ExamState {
    /// Performed Procedure Step Status (0040,0252).
    #[must_use]
    pub fn from_dicom(s: &str) -> Option<Self> {
        match s {
            "IN PROGRESS" => Some(Self::InProgress),
            "COMPLETED" => Some(Self::Completed),
            "DISCONTINUED" => Some(Self::Discontinued),
            _ => None,
        }
    }

    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::InProgress => "in-progress",
            Self::Completed => "completed",
            Self::Discontinued => "discontinued",
        }
    }
}

/// Why an exam report is not taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExamError {
    /// The instance UID is in use.
    Exists,
    /// No such exam of this client.
    Unknown,
    /// Completed or discontinued: final.
    Ended,
    NoMemory,
}

/// An exam a modality reported.  It says nothing the ordering system said:
/// it is shown beside the order and changes nothing about it.
#[derive(Debug)]
pub struct Exam {
    instance: String,
    /// Client certificate that reported the start.
    owner: [u8; KEY_PEER_LEN],
    pub state: ExamState,
    /// As the modality sent it; empty when it does not fit an identifier.
    patient: Txt<ID_MAX>,
    orders: Vec<OrderKey>,
    /// Device monotonic time of the last report.
    pub updated_ms: u64,
}

impl Exam {
    /// For an exam no kept order is known for.  PATIENT DATA.
    #[must_use]
    pub fn line(&self, now_ms: u64) -> String {
        alloc::format!(
            "exam={} exam_age={}s id={} order=none",
            self.state.name(),
            age_s(now_ms, self.updated_ms),
            or_dash(self.patient.show())
        )
    }
}

#[derive(Debug)]
pub struct ResultRow {
    /// As [`OrderRow::seq`].
    pub seq: u64,
    pub patient: Option<PatientId>,
    /// OBR-2.1 / OBR-3.1 / OBR-4 of the report the OBX belongs to.
    pub placer: Txt<ID_MAX>,
    pub filler: Txt<ID_MAX>,
    pub service: Coded,
    pub obx: Obx,
    pub received_ms: u64,
    pub source: Source,
    /// [`SpecimenRow::seq`]; the row may have left its ring since.
    pub specimen: Option<u64>,
}

/// Counts only — safe for `status`, logs and tests.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counters {
    /// ADT messages applied.
    pub adt: u32,
    /// …of which named no location and no patient already in the census.
    pub adt_unplaced: u32,
    /// Order messages / rows applied.
    pub order_msgs: u32,
    pub order_rows: u32,
    /// Result messages / rows applied.
    pub result_msgs: u32,
    pub result_rows: u32,
    /// Locations let go because the census was full.
    pub census_evicted: u32,
    /// Rows the rings dropped to make room.
    pub orders_dropped: u32,
    pub results_dropped: u32,
    /// Exams dropped to make room.
    pub exams_dropped: u32,
    /// Records not kept because the heap refused.
    pub oom: u32,
    /// Messages not applied again because their key was seen recently.
    pub duplicates: u32,
    /// Messages of a type this device does not process: acknowledged, and
    /// nothing of them kept.
    pub not_processed: u32,
}

/// What one `apply` did (counts only).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Applied {
    pub placed: u32,
    pub removed: u32,
    pub rows: u32,
}

pub struct Store {
    census: Vec<Bed>,
    /// Discharged stays, oldest first.
    left: VecDeque<Bed>,
    specimens: VecDeque<SpecimenRow>,
    orders: VecDeque<OrderRow>,
    results: VecDeque<ResultRow>,
    /// In the order they were started.
    exams: VecDeque<Exam>,
    /// The last [`SEEN_MAX`] applied keys, oldest first.
    seen: VecDeque<MsgKey>,
    counters: Counters,
    /// Next `seq` of an order or result row; survives `clear` so an id
    /// handed out before a clear never names a different row after it.
    next_seq: u64,
}

impl Default for Store {
    fn default() -> Self {
        Self::new()
    }
}

fn same_place(a: &Visit, b: &Visit) -> bool {
    a.poc == b.poc && a.room == b.room && a.bed == b.bed && a.facility == b.facility
}

/// A later message that leaves a coded field out does not un-say it.
fn keep_said(slot: &mut Coded, v: Coded) {
    if !v.is_empty() {
        *slot = v;
    }
}

impl Store {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            census: Vec::new(),
            left: VecDeque::new(),
            specimens: VecDeque::new(),
            orders: VecDeque::new(),
            results: VecDeque::new(),
            exams: VecDeque::new(),
            seen: VecDeque::new(),
            counters: Counters {
                adt: 0,
                adt_unplaced: 0,
                order_msgs: 0,
                order_rows: 0,
                result_msgs: 0,
                result_rows: 0,
                census_evicted: 0,
                orders_dropped: 0,
                results_dropped: 0,
                exams_dropped: 0,
                oom: 0,
                duplicates: 0,
                not_processed: 0,
            },
            next_seq: 1,
        }
    }

    #[must_use]
    pub fn counters(&self) -> Counters {
        self.counters
    }

    #[must_use]
    pub fn census(&self) -> &[Bed] {
        &self.census
    }

    /// The stays that ended, oldest first; `last_event` is A03.
    pub fn discharged(&self) -> impl DoubleEndedIterator<Item = &Bed> {
        self.left.iter()
    }

    pub fn specimens(&self) -> impl DoubleEndedIterator<Item = &SpecimenRow> {
        self.specimens.iter()
    }

    pub fn orders(&self) -> impl DoubleEndedIterator<Item = &OrderRow> {
        self.orders.iter()
    }

    pub fn results(&self) -> impl DoubleEndedIterator<Item = &ResultRow> {
        self.results.iter()
    }

    #[must_use]
    pub fn sizes(&self) -> (usize, usize, usize) {
        (self.census.len(), self.orders.len(), self.results.len())
    }

    /// Forget everything kept (the counters stay; they hold no patient
    /// data).  Returns how many records went.
    pub fn clear(&mut self) -> usize {
        let n = self.census.len()
            + self.left.len()
            + self.orders.len()
            + self.results.len()
            + self.exams.len();
        self.census = Vec::new();
        self.left = VecDeque::new();
        self.specimens = VecDeque::new();
        self.orders = VecDeque::new();
        self.results = VecDeque::new();
        self.exams = VecDeque::new();
        // The keys go too: after a clear the same message must be storable
        // again, and a key is sender data like the rest.
        self.seen = VecDeque::new();
        n
    }

    /// `apply`, unless `key` was applied recently: then nothing is stored,
    /// the duplicate is counted and `None` comes back (the caller still
    /// answers AA — the sender's first copy was taken).  `key` `None`
    /// (empty MSH-10) always applies.  The ring holds [`SEEN_MAX`] keys; a
    /// repeat that arrives after that many other keyed messages is applied
    /// as new.
    pub fn apply_once(
        &mut self,
        t: Typed,
        key: Option<MsgKey>,
        now_ms: u64,
        source: Source,
    ) -> Option<Applied> {
        if let Some(k) = key {
            if self.seen.iter().any(|s| *s == k) {
                self.counters.duplicates = self.counters.duplicates.saturating_add(1);
                return None;
            }
            if self.seen.len() >= SEEN_MAX {
                self.seen.pop_front();
            }
            // Heap refused: the message is still applied, only a later
            // retry of it would not be recognised.
            if self.seen.try_reserve(1).is_ok() {
                self.seen.push_back(k);
            }
        }
        Some(self.apply_from(t, now_ms, source))
    }

    /// A message whose type is not processed was acknowledged (2026-12-23).
    pub fn note_not_processed(&mut self) {
        self.counters.not_processed = self.counters.not_processed.saturating_add(1);
    }

    /// [`Store::apply_from`] with nothing known about the sender.
    pub fn apply(&mut self, t: Typed, now_ms: u64) -> Applied {
        self.apply_from(t, now_ms, Source::default())
    }

    pub fn apply_from(&mut self, t: Typed, now_ms: u64, source: Source) -> Applied {
        match t {
            Typed::Adt(a) => self.apply_adt(a, now_ms, source),
            Typed::Orders(o) => self.apply_orders(o, now_ms, source),
            Typed::Results(r) => self.apply_results(r, now_ms, source),
        }
    }

    /// Keep the stay A03 ended: the census entry (where the patient was),
    /// else the stay as already kept, else what the message itself says.
    fn keep_discharged(&mut self, a: Adt, now_ms: u64, source: Source) {
        let key = a.patient.key().clone();
        let mut visit = a.visit;
        let mut earlier = Vec::new();
        let known = self
            .census
            .iter()
            .find(|b| b.patient.same_as(&key) && !other_visit(&b.visit, &visit))
            .or_else(|| {
                self.left
                    .iter()
                    .rev()
                    .find(|b| b.patient.same_as(&key) && same_stay(&b.visit, &visit))
            });
        if let Some((was, e)) = known.and_then(|b| Some((b, earlier_of(b, &source)?))) {
            earlier = e;
            let said = visit;
            visit = was.visit.clone();
            if !said.discharged.is_empty() {
                visit.discharged = said.discharged;
            }
            keep_said(&mut visit.disposition, said.disposition);
            if visit.visit_number.is_empty() {
                visit.visit_number = said.visit_number;
            }
        }
        if visit.visit_number.is_empty() && !visit.has_location() {
            return;
        }
        self.forget_discharged(&key, &visit);
        if self.left.len() >= LEFT_MAX {
            self.left.pop_front();
        }
        if self.left.try_reserve(1).is_err() {
            self.counters.oom = self.counters.oom.saturating_add(1);
            return;
        }
        self.left.push_back(Bed {
            visit,
            patient: a.patient,
            last_event: a.event,
            event_time: a.event_time,
            updated_ms: now_ms,
            source,
            earlier,
        });
    }

    /// The stay is going on after all, or is told again.
    fn forget_discharged(&mut self, key: &PatientId, visit: &Visit) {
        self.left
            .retain(|b| !(b.patient.same_as(key) && same_stay(&b.visit, visit)));
    }

    /// A08 about a stay that is over changes that stay, never the census.
    /// Gives the message back when it is about no such stay.
    fn update_discharged(&mut self, a: Adt, now_ms: u64, source: &Source) -> Option<Adt> {
        let key = a.patient.key().clone();
        let Some(b) = self.left.iter_mut().find(|b| {
            !a.visit.visit_number.is_empty()
                && b.patient.same_as(&key)
                && b.visit.visit_number == a.visit.visit_number
        }) else {
            return Some(a);
        };
        if let Some(e) = earlier_of(b, source) {
            b.earlier = e;
            b.source = source.clone();
            if !a.visit.discharged.is_empty() {
                b.visit.discharged = a.visit.discharged;
            }
            keep_said(&mut b.visit.disposition, a.visit.disposition);
            keep_said(&mut b.visit.reason, a.visit.reason);
            if !a.visit.people.is_empty() {
                b.visit.people = a.visit.people;
            }
            b.patient = a.patient;
            // `last_event` stays A03: it is what says that the stay is over,
            // and an A08 does not start it again (2026-12-23).
            b.event_time = a.event_time;
            b.updated_ms = now_ms;
        }
        None
    }

    /// A13 without a place: the stay goes back to where it was, unless
    /// somebody is there now.
    fn reopen(&mut self, a: &mut Adt, source: &Source) -> Vec<Source> {
        let key = a.patient.key();
        let found = self
            .left
            .iter()
            .rev()
            .find(|b| b.patient.same_as(key) && b.visit.visit_number == a.visit.visit_number);
        let Some((b, e)) = found.and_then(|b| Some((b, earlier_of(b, source)?))) else {
            return Vec::new();
        };
        let taken = self
            .census
            .iter()
            .any(|c| same_place(&c.visit, &b.visit) || c.patient.same_as(key));
        if taken || !b.visit.has_location() {
            return Vec::new();
        }
        let said = core::mem::replace(&mut a.visit, b.visit.clone());
        a.visit.discharged = Txt::new();
        a.visit.disposition = Coded::default();
        if !said.class.is_empty() {
            a.visit.class = said.class;
        }
        keep_said(&mut a.visit.reason, said.reason);
        if !said.people.is_empty() {
            a.visit.people = said.people;
        }
        e
    }

    fn remove_patient(&mut self, key: &PatientId) -> u32 {
        let before = self.census.len();
        self.census.retain(|b| !b.patient.same_as(key));
        u32::try_from(before - self.census.len()).unwrap_or(u32::MAX)
    }

    /// ADT rules:
    ///   A03 discharge, A11 cancel admit  -> the patient leaves the census
    ///   (A03: into the [`LEFT_MAX`] discharged stays, until A13 or a new
    ///   event under the same visit number).
    ///   A01 admit, A02 transfer, A04 register, A06/A07 class change, A08
    ///   update, A12 cancel transfer, A13 cancel discharge, WITH a PV1-3
    ///   location -> the patient is at that location
    ///   and nowhere else; whoever the census had there is replaced (the
    ///   ADT system is the authority on who is in a bed).
    ///   The same events WITHOUT a location -> a patient already in the
    ///   census keeps the place and gets the new demographics; a patient
    ///   who is not is counted `adt_unplaced` and not kept (the census is
    ///   keyed by place).
    fn apply_adt(&mut self, mut a: Adt, now_ms: u64, source: Source) -> Applied {
        self.counters.adt = self.counters.adt.saturating_add(1);
        let mut out = Applied::default();
        let key = a.patient.key().clone();
        if matches!(a.event, AdtEvent::A03 | AdtEvent::A11) {
            if a.event == AdtEvent::A03 {
                self.keep_discharged(a, now_ms, source);
            } else if !a.visit.visit_number.is_empty() {
                self.forget_discharged(&key, &a.visit);
            }
            out.removed = self.remove_patient(&key);
            return out;
        }
        if a.event == AdtEvent::A08 {
            match self.update_discharged(a, now_ms, &source) {
                Some(back) => a = back,
                None => return out,
            }
        }
        let mut earlier = Vec::new();
        if a.event == AdtEvent::A13 && !a.visit.has_location() {
            earlier = self.reopen(&mut a, &source);
        }
        if a.visit.has_location() {
            self.forget_discharged(&key, &a.visit);
        }
        if !a.visit.has_location() {
            if let Some(b) = self.census.iter_mut().find(|b| b.patient.same_as(&key)) {
                // Keep the place; PV1-3 was empty in this message.
                match earlier_of(b, &source).filter(|_| !other_visit(&b.visit, &a.visit)) {
                    Some(e) => b.earlier = e,
                    None => {
                        // Another stay: what was said of the last one is not
                        // said of this one.  The place is all there is.
                        b.visit.admitted = Txt::new();
                        b.visit.reason = Coded::default();
                        b.visit.people = Vec::new();
                        b.earlier = Vec::new();
                    }
                }
                b.visit.class = a.visit.class;
                if !a.visit.admitted.is_empty() {
                    b.visit.admitted = a.visit.admitted;
                }
                if !a.visit.visit_number.is_empty() {
                    b.visit.visit_number = a.visit.visit_number;
                }
                keep_said(&mut b.visit.reason, a.visit.reason);
                if !a.visit.people.is_empty() {
                    b.visit.people = a.visit.people;
                }
                b.source = source;
                b.patient = a.patient;
                b.last_event = a.event;
                b.event_time = a.event_time;
                b.updated_ms = now_ms;
                out.placed = 1;
            } else {
                self.counters.adt_unplaced = self.counters.adt_unplaced.saturating_add(1);
            }
            return out;
        }
        // One place per patient: leave wherever the census had them.
        let mut visit = a.visit;
        // A transfer or update that leaves PV1-44 out does not un-say the
        // admit time; a different visit number is a different stay.
        // The same for its reason and its care providers.
        let known = self
            .census
            .iter()
            .find(|b| b.patient.same_as(&key) && !other_visit(&b.visit, &visit));
        if let Some((b, e)) = known.and_then(|b| Some((b, earlier_of(b, &source)?))) {
            earlier = e;
            if visit.admitted.is_empty() {
                visit.admitted = b.visit.admitted.clone();
            }
            if visit.reason.is_empty() {
                visit.reason = b.visit.reason.clone();
            }
            if visit.people.is_empty() {
                visit.people = b.visit.people.clone();
            }
        }
        let before = self.census.len();
        self.census
            .retain(|b| !b.patient.same_as(&key) || same_place(&b.visit, &visit));
        out.removed = u32::try_from(before - self.census.len()).unwrap_or(u32::MAX);
        let bed = Bed {
            visit,
            patient: a.patient,
            last_event: a.event,
            event_time: a.event_time,
            updated_ms: now_ms,
            source,
            earlier,
        };
        if let Some(slot) = self
            .census
            .iter_mut()
            .find(|b| same_place(&b.visit, &bed.visit))
        {
            *slot = bed;
            out.placed = 1;
            return out;
        }
        if self.census.len() >= CENSUS_MAX {
            let oldest = self
                .census
                .iter()
                .enumerate()
                .min_by_key(|(_, b)| b.updated_ms)
                .map(|(i, _)| i);
            if let Some(i) = oldest {
                self.census.swap_remove(i);
                self.counters.census_evicted = self.counters.census_evicted.saturating_add(1);
            }
        }
        if self.census.try_reserve(1).is_err() {
            self.counters.oom = self.counters.oom.saturating_add(1);
            return out;
        }
        self.census.push(bed);
        out.placed = 1;
        out
    }

    fn apply_orders(&mut self, m: OrderMsg, now_ms: u64, source: Source) -> Applied {
        self.counters.order_msgs = self.counters.order_msgs.saturating_add(1);
        let mut out = Applied::default();
        let patient = m.patient.as_ref().map(|p| p.key().clone());
        for order in m.orders {
            if self.orders.len() >= ORDERS_MAX {
                self.orders.pop_front();
                self.counters.orders_dropped = self.counters.orders_dropped.saturating_add(1);
            }
            if self.orders.try_reserve(1).is_err() {
                self.counters.oom = self.counters.oom.saturating_add(1);
                continue;
            }
            let seq = self.next_seq;
            self.next_seq = self.next_seq.wrapping_add(1);
            self.orders.push_back(OrderRow {
                seq,
                kind: m.kind,
                patient: patient.clone(),
                order,
                received_ms: now_ms,
                source: source.clone(),
            });
            self.counters.order_rows = self.counters.order_rows.saturating_add(1);
            out.rows += 1;
        }
        out
    }

    fn apply_results(&mut self, m: ResultMsg, now_ms: u64, source: Source) -> Applied {
        self.counters.result_msgs = self.counters.result_msgs.saturating_add(1);
        let mut out = Applied::default();
        let patient = m.patient.as_ref().map(|p| p.key().clone());
        for report in m.reports {
            let specimen = report.specimen.and_then(|x| self.add_specimen(x, &patient));
            for obx in report.obx {
                if self.results.len() >= RESULTS_MAX {
                    self.results.pop_front();
                    self.counters.results_dropped = self.counters.results_dropped.saturating_add(1);
                }
                if self.results.try_reserve(1).is_err() {
                    self.counters.oom = self.counters.oom.saturating_add(1);
                    continue;
                }
                let seq = self.next_seq;
                self.next_seq = self.next_seq.wrapping_add(1);
                self.results.push_back(ResultRow {
                    seq,
                    patient: patient.clone(),
                    placer: report.placer.clone(),
                    filler: report.filler.clone(),
                    service: report.service.clone(),
                    obx,
                    received_ms: now_ms,
                    source: source.clone(),
                    specimen,
                });
                self.counters.result_rows = self.counters.result_rows.saturating_add(1);
                out.rows += 1;
            }
        }
        out
    }

    fn add_specimen(&mut self, specimen: Specimen, patient: &Option<PatientId>) -> Option<u64> {
        if self.specimens.len() >= SPECIMENS_MAX {
            self.specimens.pop_front();
        }
        if self.specimens.try_reserve(1).is_err() {
            self.counters.oom = self.counters.oom.saturating_add(1);
            return None;
        }
        let seq = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1);
        self.specimens.push_back(SpecimenRow {
            seq,
            patient: patient.clone(),
            specimen,
        });
        Some(seq)
    }

    /// The exam that makes room for a new one of `owner`: of the client
    /// that holds the most (`owner` itself when level), an ended one first,
    /// else its oldest.  So a client that floods the table pushes out its
    /// own exams, and nobody is kept from reporting.
    fn exam_to_drop(&self, owner: &[u8; KEY_PEER_LEN]) -> Option<usize> {
        let held = |o: &[u8; KEY_PEER_LEN]| self.exams.iter().filter(|e| e.owner == *o).count();
        let busiest = self
            .exams
            .iter()
            .map(|e| e.owner)
            .max_by_key(|o| (held(o), o == owner))?;
        let of = |ended: bool| {
            self.exams
                .iter()
                .position(|e| e.owner == busiest && (!ended || e.state != ExamState::InProgress))
        };
        of(true).or_else(|| of(false))
    }

    /// An exam has started.
    pub fn exam_start(
        &mut self,
        instance: &str,
        owner: &[u8; KEY_PEER_LEN],
        patient: &str,
        orders: Vec<OrderKey>,
        now_ms: u64,
    ) -> Result<(), ExamError> {
        if self.exams.iter().any(|e| e.instance == instance) {
            return Err(ExamError::Exists);
        }
        let full = self.exams.len() >= EXAMS_MAX;
        if let Some(i) = full.then(|| self.exam_to_drop(owner)).flatten() {
            self.counters.exams_dropped = self.counters.exams_dropped.saturating_add(1);
            // An earlier exam of the same client must not stand for the
            // order again.  Another client's report is not its to remove.
            if let Some(gone) = self.exams.remove(i) {
                let before = self.exams.iter_mut().take(i);
                for e in before.filter(|e| e.owner == gone.owner) {
                    e.orders.retain(|k| !gone.orders.contains(k));
                }
            }
        }
        if self.exams.try_reserve(1).is_err() {
            self.counters.oom = self.counters.oom.saturating_add(1);
            return Err(ExamError::NoMemory);
        }
        self.exams.push_back(Exam {
            instance: String::from(instance),
            owner: *owner,
            state: ExamState::InProgress,
            patient: Txt::from_raw(patient.as_bytes()).unwrap_or_default(),
            orders,
            updated_ms: now_ms,
        });
        Ok(())
    }

    /// A further report on an exam, by the client that started it.
    pub fn exam_update(
        &mut self,
        instance: &str,
        owner: &[u8; KEY_PEER_LEN],
        state: Option<ExamState>,
        now_ms: u64,
    ) -> Result<(), ExamError> {
        let e = self
            .exams
            .iter_mut()
            .find(|e| e.instance == instance && e.owner == *owner)
            .ok_or(ExamError::Unknown)?;
        if e.state != ExamState::InProgress {
            return Err(ExamError::Ended);
        }
        e.state = state.unwrap_or(e.state);
        e.updated_ms = now_ms;
        Ok(())
    }

    /// The exam started last for this order, how it stands in words and how
    /// many there were.  When another client says otherwise about the order
    /// the word is `conflicting`: neither report replaces the other.
    #[must_use]
    pub fn exam_of(&self, r: &OrderRow) -> Option<(&Exam, &'static str, usize)> {
        let key = r.key()?;
        let of = || self.exams.iter().filter(|e| e.orders.contains(&key));
        let last = of().last()?;
        let disputed = of().any(|e| e.owner != last.owner && e.state != last.state);
        let word = if disputed {
            "conflicting"
        } else {
            last.state.name()
        };
        Some((last, word, of().count()))
    }

    /// The modality reported this order done and nothing says otherwise: the
    /// last exam completed, none for the order still runs, no other client
    /// disagrees, and the ordering system has not sent the order again since
    /// (then it has the last word).  Any doubt is `false`.
    #[must_use]
    pub fn exam_done(&self, r: &OrderRow) -> bool {
        let (Some(key), Some((last, word, _))) = (r.key(), self.exam_of(r)) else {
            return false;
        };
        word == ExamState::Completed.name()
            && r.received_ms <= last.updated_ms
            && !self
                .exams
                .iter()
                .any(|e| e.state == ExamState::InProgress && e.orders.contains(&key))
    }

    /// Exams no kept order is known for.
    pub fn loose_exams(&self) -> impl Iterator<Item = &Exam> {
        let kept: Vec<OrderKey> = self.orders.iter().filter_map(OrderRow::key).collect();
        self.exams
            .iter()
            .filter(move |e| !e.orders.iter().any(|k| kept.contains(k)))
    }

    /// [`order_line`] and how the exam for it stands.  PATIENT DATA.
    #[must_use]
    pub fn order_line(&self, r: &OrderRow, now_ms: u64) -> String {
        let mut s = order_line(r, now_ms);
        let Some((e, word, n)) = self.exam_of(r) else {
            s.push_str(" exam=-");
            return s;
        };
        let _ = write!(s, " exam={word} exam_age={}s", age_s(now_ms, e.updated_ms));
        if n > 1 {
            let _ = write!(s, " exams={n}");
        }
        s
    }

    /// One line of counts.  No patient data: fit for `status` and the log.
    #[must_use]
    /// Messages taken since boot, by kind.  Counts only.
    pub fn received_line(&self) -> String {
        let c = self.counters;
        alloc::format!(
            "adt_msgs={} order_msgs={} result_msgs={} not_processed={} duplicates={}",
            c.adt,
            c.order_msgs,
            c.result_msgs,
            c.not_processed,
            c.duplicates
        )
    }

    pub fn status_line(&self) -> String {
        let c = self.counters;
        let (beds, orders, results) = self.sizes();
        let mut s = String::new();
        let _ = write!(
            s,
            "census={beds}/{CENSUS_MAX} orders={orders}/{ORDERS_MAX} results={results}/{RESULTS_MAX} exams={}/{EXAMS_MAX} adt={} unplaced={} order_msgs={} result_msgs={} census_evicted={} orders_dropped={} results_dropped={} exams_dropped={} oom={} not_processed={} duplicates={}",
            self.exams.len(),
            c.adt,
            c.adt_unplaced,
            c.order_msgs,
            c.result_msgs,
            c.census_evicted,
            c.orders_dropped,
            c.results_dropped,
            c.exams_dropped,
            c.oom,
            c.not_processed,
            c.duplicates
        );
        s
    }
}

// ── Display lines (PATIENT DATA: the caller prints them untee'd) ────────────

fn age_s(now_ms: u64, then_ms: u64) -> u64 {
    now_ms.saturating_sub(then_ms) / 1000
}

fn or_dash(s: &str) -> &str {
    if s.is_empty() {
        "-"
    } else {
        s
    }
}

fn id_text(id: Option<&PatientId>) -> String {
    let mut s = String::new();
    match id {
        Some(p) if !p.authority.is_empty() => {
            let _ = write!(s, "{}@{}", p.id.show(), p.authority.show());
        }
        Some(p) => s.push_str(p.id.show()),
        None => s.push('-'),
    }
    s
}

/// `ICU/R12/B3  id=MRN123@HOSP  name=Doe, Jane  born=19800102 sex=F class=I
/// visit=V0001 event=A01 at=20261212101455 age=12s`
#[must_use]
pub fn census_line(b: &Bed, now_ms: u64) -> String {
    let mut s = String::new();
    let _ = write!(
        s,
        "{}/{}/{}  id={}  name={}, {}  born={} sex={} class={} visit={} event={} at={} age={}s",
        or_dash(b.visit.poc.show()),
        or_dash(b.visit.room.show()),
        or_dash(b.visit.bed.show()),
        id_text(Some(b.patient.key())),
        or_dash(b.patient.family.show()),
        or_dash(b.patient.given.show()),
        or_dash(b.patient.birth.show()),
        or_dash(b.patient.sex.show()),
        or_dash(b.visit.class.show()),
        or_dash(b.visit.visit_number.show()),
        b.last_event.name(),
        or_dash(b.event_time.show()),
        age_s(now_ms, b.updated_ms)
    );
    s
}

#[must_use]
fn order_line(r: &OrderRow, now_ms: u64) -> String {
    let o = &r.order;
    let mut s = String::new();
    let _ = write!(
        s,
        "{} control={} status={} placer={} filler={} id={} service={} {} [{}] requested={} observed={} age={}s",
        r.kind.name(),
        or_dash(o.control.show()),
        or_dash(o.status.show()),
        or_dash(o.placer.show()),
        or_dash(o.filler.show()),
        id_text(r.patient.as_ref()),
        or_dash(o.service.code.show()),
        or_dash(o.service.text.show()),
        or_dash(o.service.system.show()),
        or_dash(o.requested.show()),
        or_dash(o.observed.show()),
        age_s(now_ms, r.received_ms)
    );
    s
}

#[must_use]
pub fn result_line(r: &ResultRow, now_ms: u64) -> String {
    let x = &r.obx;
    let mut s = String::new();
    let _ = write!(
        s,
        "id={} {} {} [{}] = ",
        id_text(r.patient.as_ref()),
        or_dash(x.id.code.show()),
        or_dash(x.id.text.show()),
        or_dash(x.id.system.show()),
    );
    if x.value_omitted {
        let _ = write!(s, "<not kept: {} bytes>", x.value_len);
    } else {
        s.push_str(or_dash(x.value.show()));
    }
    let _ = write!(
        s,
        " {} type={} range={} flags={} status={} at={} order={}/{} age={}s",
        or_dash(x.units.show()),
        or_dash(x.value_type.show()),
        or_dash(x.range.show()),
        or_dash(x.flags.show()),
        or_dash(x.status.show()),
        or_dash(x.time.show()),
        or_dash(r.placer.show()),
        or_dash(r.filler.show()),
        age_s(now_ms, r.received_ms)
    );
    if x.value_more {
        s.push_str(" (+repetitions not kept)");
    }
    s
}

// ── Tests (host-target only; mounted by tests/kernel_unit_tests.rs) ─────────

#[cfg(test)]
mod tests {
    use super::super::hl7_msg::parse;
    use super::*;

    fn msg(mtype: &str, rest: &str) -> Typed {
        let m = format!("MSH|^~\\&|S|F|R|G|20261212||{mtype}|C|P|2.5\r{rest}");
        parse(m.as_bytes()).expect("parse").expect("processed")
    }

    fn adt(event: &str, id: &str, loc: &str) -> Typed {
        msg(
            &format!("ADT^{event}"),
            &format!("PID|1||{id}^^^H||Fam{id}^Giv\rPV1|1|I|{loc}\r"),
        )
    }

    fn who(s: &Store) -> Vec<(String, String)> {
        let mut v: Vec<_> = s
            .census()
            .iter()
            .map(|b| {
                (
                    b.visit.bed.show().to_string(),
                    b.patient.key().id.show().to_string(),
                )
            })
            .collect();
        v.sort();
        v
    }

    fn pair(a: &str, b: &str) -> (String, String) {
        (a.to_string(), b.to_string())
    }

    #[test]
    fn admit_transfer_discharge() {
        let mut s = Store::new();
        assert_eq!(s.apply(adt("A01", "P1", "ICU^1^B1"), 10).placed, 1);
        s.apply(adt("A01", "P2", "ICU^1^B2"), 20);
        assert_eq!(who(&s), [pair("B1", "P1"), pair("B2", "P2")]);
        // Transfer: P1 is in B3 and no longer in B1.
        let a = s.apply(adt("A02", "P1", "ICU^2^B3"), 30);
        assert_eq!((a.placed, a.removed), (1, 1));
        assert_eq!(who(&s), [pair("B2", "P2"), pair("B3", "P1")]);
        // Discharge, then cancel discharge puts the patient back.
        assert_eq!(s.apply(adt("A03", "P2", "ICU^1^B2"), 40).removed, 1);
        assert_eq!(who(&s), [pair("B3", "P1")]);
        s.apply(adt("A13", "P2", "ICU^1^B2"), 50);
        assert_eq!(who(&s), [pair("B2", "P2"), pair("B3", "P1")]);
        // Cancel admit.
        s.apply(adt("A11", "P1", ""), 60);
        assert_eq!(who(&s), [pair("B2", "P2")]);
        // A discharge for somebody unknown changes nothing.
        assert_eq!(s.apply(adt("A03", "P9", ""), 70), Applied::default());
        assert_eq!(s.counters().adt, 7);
    }

    #[test]
    fn a_bed_holds_one_patient_and_a_patient_one_bed() {
        let mut s = Store::new();
        s.apply(adt("A01", "P1", "W^1^B1"), 1);
        // Somebody else admitted to the same bed replaces the occupant.
        s.apply(adt("A01", "P2", "W^1^B1"), 2);
        assert_eq!(who(&s), [pair("B1", "P2")]);
        // Same id under another assigning authority is another patient.
        let other = msg("ADT^A01", "PID|1||P2^^^OTHER\rPV1|1|I|W^1^B2\r");
        s.apply(other, 3);
        assert_eq!(s.census().len(), 2);
        // Re-admit to the same place: still one row, refreshed.
        s.apply(adt("A08", "P2", "W^1^B1"), 9);
        assert_eq!(s.census().len(), 2);
        let b = s
            .census()
            .iter()
            .find(|b| b.patient.key().authority.show() == "H")
            .unwrap();
        assert_eq!((b.last_event, b.updated_ms), (AdtEvent::A08, 9));
    }

    #[test]
    fn update_without_a_location_keeps_the_place() {
        let mut s = Store::new();
        s.apply(adt("A01", "P1", "W^1^B1"), 1);
        let upd = msg("ADT^A08", "PID|1||P1^^^H||Newname^Giv\rPV1|1|I\r");
        assert_eq!(s.apply(upd, 5).placed, 1);
        let b = &s.census()[0];
        assert_eq!(b.visit.bed.show(), "B1");
        assert_eq!(b.patient.family.show(), "Newname");
        // An outpatient registration with no place is counted, not kept.
        let reg = msg("ADT^A04", "PID|1||P7^^^H\rPV1|1|O\r");
        assert_eq!(s.apply(reg, 6), Applied::default());
        assert_eq!(s.counters().adt_unplaced, 1);
        assert_eq!(s.census().len(), 1);
    }

    #[test]
    fn a_full_census_lets_go_of_the_stalest_location() {
        let mut s = Store::new();
        for i in 0..CENSUS_MAX {
            s.apply(
                adt("A01", &format!("P{i}"), &format!("W^1^B{i}")),
                100 + i as u64,
            );
        }
        // Touch B0 so B1 is now the stalest.
        s.apply(adt("A08", "P0", "W^1^B0"), 900);
        s.apply(adt("A01", "PX", "W^9^BX"), 901);
        assert_eq!(s.census().len(), CENSUS_MAX);
        assert_eq!(s.counters().census_evicted, 1);
        assert!(!who(&s).contains(&pair("B1", "P1")));
        assert!(who(&s).contains(&pair("B0", "P0")));
        assert!(who(&s).contains(&pair("BX", "PX")));
    }

    #[test]
    fn rings_keep_the_most_recent_rows() {
        let mut s = Store::new();
        for i in 0..ORDERS_MAX + 3 {
            let m = msg("ORM^O01", &format!("PID|1||P\rORC|NW|PL{i}\r"));
            assert_eq!(s.apply(m, i as u64).rows, 1);
        }
        assert_eq!(s.sizes().1, ORDERS_MAX);
        assert_eq!(s.counters().orders_dropped, 3);
        assert_eq!(s.orders().next().unwrap().order.placer.show(), "PL3");
        let last = s.orders().next_back().unwrap();
        assert_eq!(last.order.placer.show(), format!("PL{}", ORDERS_MAX + 2));
        assert_eq!(last.patient.as_ref().unwrap().id.show(), "P");

        // 18 messages of 60 OBX = 1080 rows into a ring of 1024.
        let obx: String = (0..60)
            .map(|k| format!("OBX|{k}|NM|C{k}^t||{k}|u\r"))
            .collect();
        for i in 0..18 {
            let m = msg("ORU^R01", &format!("OBR|1|O{i}||S^svc\r{obx}"));
            assert_eq!(s.apply(m, 1000 + i).rows, 60);
        }
        assert_eq!(s.sizes().2, RESULTS_MAX);
        assert_eq!(s.counters().results_dropped, 1080 - RESULTS_MAX as u32);
        assert_eq!(s.counters().result_rows, 1080);
        let newest = s.results().next_back().unwrap();
        assert_eq!(newest.placer.show(), "O17");
        assert_eq!(newest.obx.value.show(), "59");
        assert!(newest.patient.is_none());
    }

    #[test]
    fn a_repeated_control_id_is_applied_once() {
        let oru = || msg("ORU^R01", "PID|1||P\rOBR|1\rOBX|1|NM|C^t||1\r");
        const PEER: [u8; KEY_PEER_LEN] = [7; KEY_PEER_LEN];
        let key =
            |app: &str, ctrl: &str| MsgKey::new(&PEER, app.as_bytes(), b"FAC", ctrl.as_bytes());
        let mut s = Store::new();
        assert_eq!(
            s.apply_once(oru(), key("LAB", "C1"), 1, Source::default())
                .map(|a| a.rows),
            Some(1)
        );
        // The retry: nothing stored, counted.
        assert_eq!(
            s.apply_once(oru(), key("LAB", "C1"), 2, Source::default()),
            None
        );
        assert_eq!((s.sizes().2, s.counters().duplicates), (1, 1));
        assert_eq!(s.counters().result_msgs, 1);
        // Another sender, another facility or another id is another message.
        assert!(s
            .apply_once(oru(), key("LAB2", "C1"), 3, Source::default())
            .is_some());
        assert!(s
            .apply_once(
                oru(),
                MsgKey::new(&PEER, b"LAB", b"FAC2", b"C1"),
                3,
                Source::default()
            )
            .is_some());
        assert!(s
            .apply_once(oru(), key("LAB", "C2"), 3, Source::default())
            .is_some());
        // Another client certificate under the same MSH-3/4/10 is another
        // message: one sender cannot make another's message a repeat.
        assert!(s
            .apply_once(
                oru(),
                MsgKey::new(&[8; KEY_PEER_LEN], b"LAB", b"FAC", b"C1"),
                3,
                Source::default(),
            )
            .is_some());
        // An empty MSH-10 is never a duplicate.
        assert!(key("LAB", "").is_none());
        assert!(s.apply_once(oru(), None, 4, Source::default()).is_some());
        assert!(s.apply_once(oru(), None, 4, Source::default()).is_some());
        assert_eq!((s.sizes().2, s.counters().duplicates), (7, 1));
        // A part that cannot be held gives no key rather than a cut one.
        assert!(MsgKey::new(&PEER, &[b'a'; KEY_PART_MAX + 1], b"", b"C").is_none());
        assert!(MsgKey::new(&PEER, &[b'a'; KEY_PART_MAX], b"", b"C").is_some());
        // ADT too: a repeated admit does not count twice.
        assert!(s
            .apply_once(
                adt("A01", "P1", "W^1^B1"),
                key("ADT", "A1"),
                5,
                Source::default()
            )
            .is_some());
        assert!(s
            .apply_once(
                adt("A01", "P1", "W^1^B1"),
                key("ADT", "A1"),
                6,
                Source::default()
            )
            .is_none());
        assert_eq!(s.counters().adt, 1);
        assert!(
            s.status_line().ends_with(" duplicates=2"),
            "{}",
            s.status_line()
        );
    }

    #[test]
    fn the_seen_ring_wraps_and_clear_empties_it() {
        let orm = || msg("ORM^O01", "ORC|NW|PL\r");
        let key = |i: usize| {
            MsgKey::new(
                &[7; KEY_PEER_LEN],
                b"APP",
                b"FAC",
                format!("C{i}").as_bytes(),
            )
        };
        let mut s = Store::new();
        for i in 0..SEEN_MAX {
            assert!(s.apply_once(orm(), key(i), 1, Source::default()).is_some());
        }
        // All SEEN_MAX are remembered …
        assert!(s.apply_once(orm(), key(0), 2, Source::default()).is_none());
        assert!(s
            .apply_once(orm(), key(SEEN_MAX - 1), 2, Source::default())
            .is_none());
        // … one more pushes the oldest (C0) out, and only that one.
        assert!(s
            .apply_once(orm(), key(SEEN_MAX), 3, Source::default())
            .is_some());
        assert!(s.apply_once(orm(), key(1), 4, Source::default()).is_none());
        assert!(s.apply_once(orm(), key(0), 4, Source::default()).is_some());
        assert_eq!(s.counters().duplicates, 3);
        // Clear forgets the keys with the records.
        s.clear();
        assert!(s
            .apply_once(orm(), key(SEEN_MAX), 5, Source::default())
            .is_some());
        assert_eq!(s.sizes().1, 1);
    }

    #[test]
    fn status_line_has_counts_and_no_patient_data() {
        let mut s = Store::new();
        s.apply(adt("A01", "SECRETID", "W^1^B1"), 1);
        s.apply(
            msg(
                "ORU^R01",
                "PID|1||SECRETID\rOBR|1\rOBX|1|ST|C^t||SECRETVAL\r",
            ),
            2,
        );
        let line = s.status_line();
        assert!(
            line.starts_with("census=1/256 orders=0/256 results=1/1024 exams=0/256 adt=1 "),
            "{line}"
        );
        assert!(!line.contains("SECRET"));
        assert_eq!(
            s.received_line(),
            "adt_msgs=1 order_msgs=0 result_msgs=1 not_processed=0 duplicates=0"
        );
        assert!(!format!("{:?}", s.census()).contains("SECRET"));
        assert_eq!(s.clear(), 2);
        assert_eq!(s.sizes(), (0, 0, 0));
        assert_eq!(s.counters().adt, 1, "counters survive a clear");
    }

    #[test]
    fn full_store_heap_is_bounded() {
        use core::mem::size_of;
        let bytes = (CENSUS_MAX + LEFT_MAX) * size_of::<Bed>()
            + ORDERS_MAX * size_of::<OrderRow>()
            + RESULTS_MAX * size_of::<ResultRow>()
            + SPECIMENS_MAX * size_of::<SpecimenRow>()
            // One order each; an exam for several holds more of them.
            + EXAMS_MAX * (size_of::<Exam>() + size_of::<OrderKey>() + 64);
        eprintln!(
            "store: {bytes} B (bed {} order {} result {} specimen {})",
            size_of::<Bed>(),
            size_of::<OrderRow>(),
            size_of::<ResultRow>(),
            size_of::<SpecimenRow>()
        );
        assert!(bytes < 4 * 1024 * 1024, "{bytes}");
    }

    #[test]
    fn display_lines() {
        let mut s = Store::new();
        s.apply(
            msg(
                "ADT^A01",
                "EVN|A01|20261212101455\rPID|1||MRN1^^^HOSP||Doe^Jane||19800102|F\rPV1|1|I|ICU^R12^B3||||||||||||||||V1\r",
            ),
            1_000,
        );
        assert_eq!(
            census_line(&s.census()[0], 13_500),
            "ICU/R12/B3  id=MRN1@HOSP  name=Doe, Jane  born=19800102 sex=F class=I visit=V1 event=A01 at=20261212101455 age=12s"
        );
        s.apply(
            msg(
                "ORU^R01",
                &format!(
                    "PID|1||MRN1\rOBR|1|PL|FL|P^panel\rOBX|1|NM|8867-4^Heart rate^LN||72|/min|60-100|H|||F|||2026\rOBX|2|TX|N^note||{}\r",
                    "z".repeat(200)
                ),
            ),
            2_000,
        );
        let rows: Vec<_> = s.results().collect();
        assert_eq!(
            result_line(rows[0], 2_000),
            "id=MRN1 8867-4 Heart rate [LN] = 72 /min type=NM range=60-100 flags=H status=F at=2026 order=PL/FL age=0s"
        );
        assert!(result_line(rows[1], 2_000).contains("= <not kept: 200 bytes> - type=TX"));
        s.apply(msg("OML^O21", "ORC|NW|PL9||||\rOBR|1|||X^svc^L\r"), 3_000);
        assert_eq!(
            s.order_line(s.orders().next().unwrap(), 4_000),
            "OML^O21 control=NW status=- placer=PL9 filler=- id=- service=X svc [L] requested=- observed=- age=1s exam=-"
        );
    }

    #[test]
    fn a_discharged_stay_is_kept_until_it_goes_on() {
        let mut s = Store::new();
        let msg = |ev: &str, pv1: &str| {
            let m = format!("MSH|^~\\&|A|B|||2026||ADT^{ev}|C|P|2.5\rPID|1||P1^^^H^MR\r{pv1}\r");
            super::super::hl7_msg::parse(m.as_bytes())
                .expect("parse")
                .expect("typed")
        };
        let v = "|".repeat(16);
        let place = format!("PV1|1|I|W^1^A{v}V1");
        let end = format!("PV1|1|I|{v}V1{}01{}20261213", "|".repeat(17), "|".repeat(9));
        s.apply(msg("A01", &place), 1);
        s.apply(msg("A03", &end), 2);
        assert_eq!(s.census().len(), 0);
        let b = s.discharged().next().expect("kept");
        // The place is the census's, the end is the message's.
        assert_eq!(b.visit.poc.as_str(), Some("W"));
        assert_eq!(b.visit.disposition.code.as_str(), Some("01"));
        assert_eq!(b.visit.discharged.as_str(), Some("20261213"));
        // Told twice: kept once.  An update without a place changes nothing.
        s.apply(msg("A03", &end), 3);
        s.apply(msg("A08", &format!("PV1|1|I|{v}V1")), 4);
        assert_eq!(s.discharged().count(), 1);
        s.apply(msg("A13", &place), 5);
        assert_eq!((s.census().len(), s.discharged().count()), (1, 0));
        // Bounded, oldest first; `clear` takes them too.
        for i in 0..LEFT_MAX + 3 {
            s.apply(msg("A03", &format!("PV1|1|I|{v}N{i}")), 6);
        }
        assert_eq!(s.discharged().count(), LEFT_MAX);
        s.clear();
        assert_eq!(s.discharged().count(), 0);
    }

    #[test]
    fn two_stays_of_one_patient_do_not_mix() {
        let src = |f: &str| Source {
            facility: Txt::from_raw(f.as_bytes()).expect("fits"),
            ..Source::default()
        };
        let mut s = Store::new();
        let mut told = |s: &mut Store,
                        from: &str,
                        ev: &str,
                        place: &str,
                        visit: &str,
                        more: &str| {
            let m = format!("MSH|^~\\&|A|{from}|||2026||ADT^{ev}|C|P|2.5\rPID|1||P1^^^H^MR\rPV1|1|I|{place}{}{visit}{more}\r", "|".repeat(16));
            let t = super::super::hl7_msg::parse(m.as_bytes())
                .expect("parse")
                .expect("typed");
            s.apply_from(t, 1, src(from))
        };
        let since = |t: &str| format!("{}{t}\rPV2|||R1^Pain^L", "|".repeat(25));
        told(&mut s, "F1", "A01", "W^1^A", "V1", &since("20261201"));
        // Another visit without a place takes nothing over.
        told(&mut s, "F1", "A08", "", "V2", "");
        let b = &s.census()[0];
        assert_eq!(b.visit.visit_number.as_str(), Some("V2"));
        assert!(b.visit.admitted.is_empty() && b.visit.reason.is_empty());
        // V1 again, transferred by a second facility: both are named.
        let mut s = Store::new();
        told(&mut s, "F1", "A01", "W^1^A", "V1", &since("20261201"));
        told(&mut s, "F2", "A02", "W^2^A", "V1", "");
        assert_eq!(s.census()[0].earlier[0].facility.as_str(), Some("F1"));
        assert_eq!(s.census()[0].visit.reason.code.as_str(), Some("R1"));
        // Discharged; told twice; corrected with a place: still over, whole.
        told(&mut s, "F2", "A03", "", "V1", "");
        told(&mut s, "F2", "A03", "", "V1", "");
        let how = format!("{}01", "|".repeat(17));
        told(&mut s, "F2", "A08", "W^2^A", "V1", &how);
        assert_eq!((s.census().len(), s.discharged().count()), (0, 1));
        let b = s.discharged().next().expect("kept");
        assert_eq!(b.last_event, AdtEvent::A03);
        assert_eq!(b.visit.admitted.as_str(), Some("20261201"));
        assert_eq!(b.visit.room.as_str(), Some("2"));
        assert_eq!(b.visit.disposition.code.as_str(), Some("01"));
        // A late update of the old stay leaves the new one alone.
        told(&mut s, "F1", "A01", "W^3^A", "V2", "");
        told(&mut s, "F1", "A08", "", "V1", "");
        assert_eq!(s.census()[0].visit.visit_number.as_str(), Some("V2"));
        assert_eq!(s.discharged().count(), 1);
        // The discharge cancelled without a place: back where it was.
        told(&mut s, "F1", "A03", "", "V2", "");
        told(&mut s, "F1", "A13", "", "V2", "");
        assert_eq!(s.census()[0].visit.room.as_str(), Some("3"));
        assert_eq!(s.discharged().count(), 1);
        // No visit numbers: the place keeps two stays apart.
        let mut s = Store::new();
        told(&mut s, "F1", "A01", "W^1^A", "", "");
        told(&mut s, "F1", "A03", "", "", "");
        told(&mut s, "F1", "A01", "W^2^A", "", "");
        told(&mut s, "F1", "A11", "", "", "");
        assert_eq!((s.census().len(), s.discharged().count()), (0, 1));
    }
}
