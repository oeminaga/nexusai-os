// DICOM_SCP — TLS-only DICOM Verification/Storage/Query SCP listener (port 11112).
//
// ═══════════════════════════════════════════════════════════════════════════════
// COMPLIANCE
// ═══════════════════════════════════════════════════════════════════════════════
//
// HIPAA §164.312
//   (e)(1)   – Transmission security.  Plaintext DICOM (port 104 style) is
//              ARCHITECTURALLY IMPOSSIBLE on this listener: the socket only
//              ever speaks TLS 1.3 records — there is no code path that
//              accepts or emits cleartext DIMSE.  Port 11112 is the
//              IANA-assigned "dicom-tls" service port; DICOM PS3.15 §B.1
//              (Secure Transport Connection Profile) is satisfied by
//              construction.
//   (a)(1)   – Access control (mTLS client certificate required; no
//              unauthenticated application data is ever processed).  AE
//              titles are NOT an access-control layer here — they are
//              self-asserted protocol labels; identity is the verified
//              mTLS client certificate (plus revocation sweep), and any
//              called AE title is accepted/echoed.  An AE-title ACL would
//              add no assurance beyond the certificate pin.
//   (b)      – Audit controls (association accept/reject/release/abort,
//              C-STORE persist/fail events; SOP Instance UID correlation
//              only — data-set bytes are PHI and are NEVER logged, hashed,
//              or echoed into error text).  C-FIND (2026-12-12): one
//              `dicom_query` DataRead row per query with its verdict —
//              never the identifier, a key value or what matched.
//
// IEC 62443-4-2
//   CR 1.1   – Identification and authentication (mTLS, cert-revocation sweep)
//   CR 3.1   – Communication integrity (TLS 1.3 + AEAD)
//   CR 4.1   – Information confidentiality (ChaCha20-Poly1305)
//   CR 7.1   – DoS protection (per-IP conn cap, negotiated 64 KiB PDU cap
//              enforced on inbound headers, 16 KiB command-set cap,
//              data sets spooled to disk with 1/16 of the volume kept
//              free, idle timeout; C-FIND: 16 KiB identifier cap,
//              64 elements, one query per association at a time, 4 stored
//              objects read per poll, matches sent in groups of 32)
//
// FDA Pre-Market Cybersecurity Guidance (2023) §V.B.4 / §V.B.8.
//
// ═══════════════════════════════════════════════════════════════════════════════
// TRANSPORT STACK
// ═══════════════════════════════════════════════════════════════════════════════
//
//   Application    →  DIMSE C-ECHO-RSP / C-STORE-RSP / C-FIND-RSP (dicom.rs;
//                     stored-file format and query matching: dicom_file.rs)
//   Message layer  →  DICOM Upper Layer Protocol (PS3.8 §9: A-ASSOCIATE,
//                     P-DATA-TF, A-RELEASE, A-ABORT)
//   Transport      →  TLS 1.3 (tls.rs) — mandatory, mutual
//   Network        →  TCP/IP (net.rs), port 11112 (IANA "dicom-tls")
//
// ═══════════════════════════════════════════════════════════════════════════════
// ASSOCIATION POLICY (documented per UCF AC-014 / SOC2 CC7.2 — keep in sync
// with the compliance cross-walk when changed)
// ═══════════════════════════════════════════════════════════════════════════════
//
//   - A-ASSOCIATE-RQ parseable, protocol version 1 → A-ASSOCIATE-AC with
//     per-context verdicts (dicom::negotiate_pres_context):
//       ACCEPT   Verification (1.2.840.10008.1.1), the image storage
//                classes of dicom::STORAGE_CLASSES (2026-12-23; Secondary
//                Capture alone before), Study Root FIND, Study Root GET
//                (2026-12-23), Modality Worklist FIND and Modality
//                Performed Procedure Step (2026-12-23).  Everything but
//                storage ONLY with Implicit VR Little Endian; storage with
//                the first of dicom::STORAGE_SYNTAXES the peer offers.
//                C-ECHO, C-STORE and exam reports (MPPS) need the
//                verified mTLS client certificate; C-FIND also the DICOM query scope; the
//                worklist and C-GET also the patient-read scope and an
//                operator switch each (`fhir`, `dicom-get`).  There is no per-client
//                view of the store.
//       REJECT   result 3 = abstract-syntax-not-supported,
//                result 4 = transfer-syntaxes-not-supported.
//     The association comes up even when every context is rejected so the
//     SCU sees the verdicts on the wire instead of a bare TCP drop.
//   - RQ unparseable           → A-ASSOCIATE-RJ (permanent, provider/ACSE,
//     no-reason-given) + close + audit.
//   - protocol version != 1    → A-ASSOCIATE-RJ (protocol-version-not-
//     supported) + close + audit.
//   - Any non-A-ASSOCIATE-RQ PDU before association, duplicate RQ, unknown
//     PDU type, PDV on a non-accepted context, command/data sequencing
//     violation → A-ABORT (service-provider, unexpected/unrecognized/
//     invalid-PDU-parameter) + close + audit.
//   - While a C-FIND or C-GET is being answered the only PDU with a meaning
//     is a P-DATA-TF carrying C-CANCEL-RQ (C-GET: also the C-STORE-RSP of
//     the object just sent).  Any other command, or an
//     A-RELEASE-RQ, before the final C-FIND-RSP → connection closed + audit
//     (no A-ABORT can be framed inside the queued responses).
//   - The A-ASSOCIATE-AC carries Implementation Class UID and Version Name
//     (dicom_file::IMPLEMENTATION_CLASS_UID / _VERSION_NAME).
//
// ═══════════════════════════════════════════════════════════════════════════════
// STORAGE LAYOUT
// ═══════════════════════════════════════════════════════════════════════════════
//
//   A received C-STORE object is written as a DICOM Part 10 file (PS3.10
//   §7.1, since 2026-12-12; before that the raw data set alone):
//
//       128 zero bytes, "DICM",
//       group 0002 in Explicit VR Little Endian — (0002,0000) group length,
//       (0002,0001) 00\01, (0002,0002) SOP class and (0002,0003) SOP
//       instance from the C-STORE command set, (0002,0010) the negotiated
//       transfer syntax of the storage context, (0002,0012)
//       Implementation Class UID, (0002,0013) Implementation Version Name,
//       then the data set, byte for byte as reassembled from the data PDVs.
//
//   The file is
//
//       /rec/dicom/<sop_instance_uid>.dcm          UID of ≤ 28 characters
//       /rec/dicom/u-<24 hex of SHA-256(uid)>.dcm  longer UIDs
//
//   on the single EFS2 volume (same volume as the `rec` CLI; no second
//   volume).  EFS2 path components are ≤ 32 bytes, so `<uid>.dcm` only fits
//   short UIDs; before 2026-12-12 a C-STORE with a longer UID failed at the
//   file system (0xA900).  The SOP Instance UID comes from the DIMSE command
//   set through dicom::parse_uid, which enforces the [0-9.] charset and the
//   64-byte UID limit (PS3.5), so the filename cannot carry path traversal
//   or control characters.  A stored object is never overwritten: the same
//   bytes again are a success, different bytes under a stored UID are
//   refused (0x0111) — see store_dataset.  A data set whose own SOP class /
//   instance differs from the command set's is refused (0xA900).
//
//   Readers: a Python script gets the path from the `dicom.open()` notice
//   and reads the file through the normal file API; `_medimg.dicom_parse`
//   decodes it (medimg.rs → dicom_file::decode_image).
//
// ═══════════════════════════════════════════════════════════════════════════════
// C-FIND (Study Root, 2026-12-12)
// ═══════════════════════════════════════════════════════════════════════════════
//
//   Queries run over the Part 10 files in /rec/dicom (no index: a file is
//   findable exactly while it exists).  Levels STUDY / SERIES / IMAGE; keys,
//   matching forms, refusals and limits are defined and tested in
//   dicom_file.rs (`KEYS`, `parse_query`, `Collector`).  In short:
//     - a key this SCP cannot match is ignored only when EMPTY; with a value
//       the query is refused (0xC001) — ignoring it would return more
//       patients than were asked for;
//     - matches leave in groups of FIND_BATCH while the search runs, so
//       their number is limited by the store only (64 before 2026-12-23).
//       A query that cannot be finished ends with a FAILURE status, never
//       with Success after part of the list;
//     - raw pre-2026-12-12 files and objects whose data set cannot be walked
//       are not findable.
//
// ═══════════════════════════════════════════════════════════════════════════════
// FILE SYSTEM ACCESS (2026-12-12)
// ═══════════════════════════════════════════════════════════════════════════════
//
//   EFS2 has no lock (`fs::GlobalFs` is a bare UnsafeCell) and this poll
//   runs from EVERY pump origin (svc.rs run_listener_pass): the main loop,
//   the Python VM hook, the GUI event loop, the inference per-layer
//   callback and client wait loops.  The last two can be running in the
//   middle of somebody else's file-system call, so — the screen_capture /
//   group_svc rule — everything here that touches EFS2 runs only when
//   `svc::listener_fs_legal()` says the pass came from the main loop, the
//   GUI loop or the VM hook:
//     - the C-STORE compare + write (`finish_store`): a complete object
//       that arrived on another origin waits and its C-STORE-RSP is held
//       until it is written, and an object over 1 MiB stops being read
//       from the network until a pass may write it (`spool_out`).  Before 2026-12-12 the write ran from
//       whatever origin received the last fragment;
//     - the C-FIND directory walk and file reads (`step_find`): the query
//       simply does not advance on those passes.
//   Both hold the idle timer.  A long inference therefore delays a store or
//   a query for its duration (the SCU's own DIMSE timeout decides how long
//   it waits); nothing is answered early and nothing is dropped.
//
// ═══════════════════════════════════════════════════════════════════════════════
// SCOPE LIMITS (deliberate)
// ═══════════════════════════════════════════════════════════════════════════════
//
//   - NO C-MOVE SCP: a move needs an OUTBOUND association to a third party,
//     i.e. a destination allow-list (AE title → host, port, pinned server
//     identity) and an outbound mTLS client identity.  That is a separate
//     design decision, not a missing function.
//   - C-GET (2026-12-23) returns objects on the caller's own association,
//     so it needs no destination and no outbound identity.  Hierarchical
//     Study Root retrieval by UID only.  Nothing is transcoded: an object
//     goes out in the transfer syntax it was stored with, and one the
//     client accepted no matching context (class, syntax, SCP role) for is
//     counted as failed and named in the Failed SOP Instance UID List.
//   - Modality Worklist C-FIND (2026-12-13) is answered from the HL7
//     orders the MLLP listener keeps (`dicom_mwl`), only with the query
//     grant AND the operator switch for remote reads on; not run against a
//     modality or a conformance tool.
//   - MPPS (2026-12-23, `dicom_mpps`): N-CREATE and N-SET only, no
//     N-GET and no notification.  A report is shown next to the order
//     and does not change the order.  It takes the order off the worklist
//     only under `medstream enable hide-done-exams`, off by default.  RAM only: after
//     a restart the N-SET of a running exam is answered 0x0112.
//   - NO Patient Root model, no relational queries, no sequence matching,
//     no time (TM) matching — see dicom_file.rs.
//   - Storage: the classes of dicom::STORAGE_CLASSES (images, reports,
//     waveforms, radiotherapy), kept as they arrive and not interpreted.
//     No video, presentation states or segmentations.
//   - Storage transfer syntaxes: Implicit VR LE, Explicit VR LE, JPEG
//     Baseline (Process 1) and, since 2026-12-13, lossless JPEG (Process
//     14 and its SV1 form) and RLE Lossless.  JPEG-LS and
//     JPEG 2000 are taken since 2026-12-23 and kept as they are (no
//     decoder here).  The other JPEG processes, deflate, big endian and
//     video are refused at negotiation.  The
//     listener never decodes pixel data; device Python does (`dicom_file`).

use crate::kernel::audit::{AuditAction, AuditEntry, AuditResult, AUDIT_LOG};
use crate::kernel::crypto::crc32;
use crate::kernel::crypto::sha256;
use crate::kernel::{dicom, dicom_file, fs, logging, metrics, net, session, tls};
use crate::kernel::{med_chan, med_chan_svc};
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};

// ── Configuration ───────────────────────────────────────────────────────────

/// IANA-assigned TCP port for DICOM over TLS ("dicom-tls").
pub const DICOM_SCP_PORT: u16 = 11112;

/// Maximum concurrent DICOM associations (matches the TCP layer's conn table).
const MAX_DICOM_CONNS: usize = net::MAX_TCP_CONNS;

/// Maximum connections from a single source IP.  With MAX_DICOM_CONNS=4 a
/// single misbehaving modality cannot exhaust all slots.
const MAX_CONNS_PER_SOURCE_IP: usize = 2;

/// Idle timeout in poll cycles (~60 s at the ~50 Hz service poll rate).
/// Matches mllpd: modalities/PACS hold associations open between studies,
/// and aggressive reaping would churn mTLS handshakes.  The RX-buffer cap,
/// not this timer, is the slow-loris memory bound.
const IDLE_TIMEOUT_POLLS: u32 = 3000;

/// Maximum PDU length we advertise in the A-ASSOCIATE-AC (0x51 sub-item)
/// AND enforce on inbound PDU headers.  64 KiB is far above any DIMSE
/// command set or sane PDV fragment and keeps the per-conn reassembly
/// bound tight; a peer declaring more is non-compliant and gets A-ABORT
/// (invalid-PDU-parameter-value).
const SCP_MAX_PDU_LEN: u32 = 64 * 1024;

/// Plaintext taken from TLS in one read.
const APP_READ_CHUNK: usize = 1024;

/// Hard cap on the per-conn TCP→PDU reassembly buffer: one maximal PDU plus
/// its 6-byte header, plus one read.  A read is appended BEFORE complete PDUs
/// are taken out, so the read that ends a maximal PDU may already hold the
/// start of the next; without that room a peer using the length we advertise
/// was aborted (QEMU, 2026-12-22).
const RX_BUF_CAP: usize = SCP_MAX_PDU_LEN as usize + 6 + APP_READ_CHUNK;

/// Unread plaintext above which no more ciphertext is fed to TLS.  One
/// 512-byte feed completes at most one full record plus records that lie
/// wholly inside it (same rule as mllpd.rs).
const RX_FEED_LIMIT: usize = tls::RX_HARD_CAP - 16_384 - 512;

/// Cap on one reassembled DIMSE command set.  Real C-STORE-RQ command sets
/// are ~200 bytes; 16 KiB leaves generous headroom for private command
/// elements while bounding a peer that never sets the last-fragment flag.
const CMD_BUF_CAP: usize = 16 * 1024;

/// Received bytes held in RAM before they go to the spool file (2026-12-22).
///
/// An object used to be collected whole in RAM with a 64 MiB cap.  Now one
/// larger than this is written to `/rec/dicom/.in-<slot>.part` while it
/// arrives and renamed when complete, so its size is limited by free space
/// only and an association holds about 1 MiB.  A smaller object is written
/// once, whole, as before.
const SPOOL_CHUNK: usize = 1024 * 1024;

/// Appends are whole EFS2 extents: rewriting part of an encrypted extent
/// would reuse its key stream.
const SPOOL_ALIGN: usize = dicom_file::STORE_UNIT;

/// TCP bytes one association may hand to TLS per poll.  Without more than
/// one round per poll the poll rate, not the link, sets the speed.
const RX_POLL_BUDGET: usize = 512 * 1024;

/// SOP-kind tags recorded per accepted presentation context.
const SOP_KIND_VERIFICATION: u8 = 1;
/// Any class of `dicom::STORAGE_CLASSES`.
const SOP_KIND_STORAGE: u8 = 2;
/// Study Root Query/Retrieve Information Model - FIND (2026-12-12).
const SOP_KIND_STUDY_ROOT_FIND: u8 = 3;
/// Modality Worklist - FIND (2026-12-13), answered from the kept HL7
/// orders (`dicom_mwl`).
const SOP_KIND_WORKLIST_FIND: u8 = 4;
/// Study Root Query/Retrieve Information Model - GET (2026-12-23).
const SOP_KIND_STUDY_ROOT_GET: u8 = 5;
/// Modality Performed Procedure Step (2026-12-23), kept next to the HL7
/// orders (`dicom_mpps`).
const SOP_KIND_MPPS: u8 = 6;
/// Audit resource of a C-GET (a `MED_STREAM` row with the object count).
const RETRIEVE_AUDIT: &str = "dicom/retrieve";
/// C-FIND matches collected before they are sent.
const FIND_BATCH: usize = 32;
/// Stored bytes of one object read and queued at a time by a C-GET.
const GET_READ_CHUNK: usize = 128 * 1024;
/// Audit resource of a worklist read (a `MED_STREAM` row with a count).
const WORKLIST_AUDIT: &str = "dicom/worklist";
/// Certificate scope for a remote read of kept patient data.  The value is
/// `fhir::SCOPE_FHIR_PATIENT_READ` (bit 20); it is repeated here because
/// the worklist is built without `fhir-r4` too.  Held together below.
const SCOPE_PATIENT_READ: u64 = 0x0000_0000_0010_0000;
#[cfg(feature = "fhir-r4")]
const _: () = assert!(SCOPE_PATIENT_READ == crate::kernel::fhir::SCOPE_FHIR_PATIENT_READ);

/// Stored objects one C-FIND will look at.  Equal to the volume's file
/// limit, so the whole store is always searched; the refusal past it
/// (Out of Resources) exists so the bound does not depend on that.
const MAX_FIND_SCAN: usize = 4096;

/// Stored objects one association reads per poll while a C-FIND runs.
/// The listener is polled from the cooperative service task: a query over
/// a full store must not hold the console, the display and the other
/// listeners for its whole duration, so it advances a few files at a time
/// (4096 objects ≈ 1024 polls ≈ 20 s at the ~50 Hz poll rate; the idle
/// timer is held while a query runs).  Each file costs one ≤ 4 KiB read in
/// the common case — never the pixel data (dicom_file::scan_keys).
const FIND_FILES_PER_POLL: usize = 4;

/// PDU size used for C-FIND responses when the peer stated no maximum
/// (0x51 absent or 0 = unlimited, PS3.8 §D.1).
const FIND_RSP_PDU_LEN: u32 = 16 * 1024;

/// Bound on accepted contexts tracked per association (== parser bound).
const MAX_ACCEPTED_CONTEXTS: usize = dicom::MAX_PARSED_PRES_CONTEXTS;

/// Directory received data sets are stored under (EFS2, `rec` volume).
const DICOM_STORE_DIR: &str = "/rec/dicom";

// ── Per-Connection State ────────────────────────────────────────────────────

/// One accepted presentation context.
#[derive(Clone, Copy)]
struct AcceptedCtx {
    id: u8,
    /// SOP_KIND_*.
    kind: u8,
    /// Index into `dicom::STORAGE_SYNTAXES`.
    syntax: u8,
    /// Index into `dicom::STORAGE_CLASSES` (storage contexts only).
    class: u8,
    /// The peer takes objects of this class from us (role selection).
    peer_scp: bool,
}

impl AcceptedCtx {
    const NONE: Self = Self {
        id: 0,
        kind: 0,
        syntax: 0,
        class: 0,
        peer_scp: false,
    };
}

struct DicomScpConn {
    active: bool,
    /// `net::TcpConn::accepted` of the connection this session is for.
    tcp_serial: u32,
    conn_idx: usize,
    tls: tls::TlsSession,
    session: session::SessionBinding,
    idle_polls: u32,
    /// IPv4 source address of the remote peer (per-IP limit enforcement).
    src_ip: [u8; 4],
    /// TCP→PDU streaming reassembly buffer (RX_BUF_CAP).
    rx_buf: Vec<u8>,
    /// A-ASSOCIATE-AC sent; P-DATA-TF is expected from here on.
    associated: bool,
    /// Accepted presentation contexts.
    accepted: [AcceptedCtx; MAX_ACCEPTED_CONTEXTS],
    accepted_count: usize,
    /// DIMSE command-fragment reassembly (CMD_BUF_CAP).
    cmd_buf: Vec<u8>,
    /// Parsed C-STORE-RQ awaiting its data set (None = no store in flight).
    pending_store: Option<dicom::DimseCommand>,
    /// Presentation context the pending C-STORE-RQ arrived on (for the RSP).
    pending_store_ctx: u8,
    /// Part of the object not written yet (all of it below SPOOL_CHUNK).
    data_buf: Vec<u8>,
    /// No room on the volume, heap pressure or a failed write: bytes are
    /// dropped and the last fragment gets C-STORE-RSP 0xA700.
    data_overflow: bool,
    /// Bytes of the object already in this slot's spool file.
    spooled: u64,
    /// Comparing the spool file with a stored one of the same UID:
    /// (bytes compared, offset in the spool file they start at).
    spool_cmp: Option<(u64, u64)>,
    /// A spool file may be left over (dropped association, power cut).
    spool_stale: bool,
    /// A terminal PDU (RJ / ABORT / RELEASE-RP) is queued; close as soon as
    /// the TLS + TCP queues drain so the peer actually receives it.
    close_after_flush: bool,
    /// Bytes of Part 10 header at the front of `data_buf` (2026-12-12): the
    /// header is put there when the C-STORE-RQ arrives, so the data set is
    /// appended behind it and never copied to make room.
    store_hdr_len: usize,
    /// The last data fragment has arrived but the object is not written
    /// yet: the poll that received it ran from a pump origin where EFS2
    /// must not be touched.
    store_ready: bool,
    /// Called AE title of the association — returned as Retrieve AE Title
    /// in C-FIND responses.
    called_ae: [u8; 16],
    /// The peer's maximum PDU length (0 = none stated); C-FIND responses
    /// are fragmented to it.
    peer_max_pdu: u32,
    /// The command just answered was refused; the data set that belongs to
    /// it is still arriving and is read past.  Without this the refusal was
    /// followed by an A-ABORT (a client sends both without waiting).
    skip_data: bool,
    /// Parsed C-FIND-RQ or C-GET-RQ awaiting its identifier, or N-CREATE-RQ
    /// / N-SET-RQ awaiting its data set.
    pending_find: Option<dicom::DimseCommand>,
    /// Presentation context the pending C-FIND-RQ arrived on.
    pending_find_ctx: u8,
    /// Identifier reassembly (`identifier_cap`).
    find_buf: Vec<u8>,
    /// Identifier exceeded the cap (or heap pressure): refused on the last
    /// fragment.
    find_overflow: bool,
    /// A C-FIND being matched against the store, a few files per poll.
    find_job: Option<FindJob>,
    /// A C-GET being answered.
    get_job: Option<GetJob>,
    /// C-FIND / C-GET messages on their way into the 16 KiB TLS transmit buffer.
    /// While this is not idle the kernel puts nothing else on the
    /// connection (the mllpd STREAM INTEGRITY rule): a PDU written in the
    /// middle of another one would corrupt the stream.
    out: med_chan::OutBuf,
}

/// One C-FIND in progress.
struct FindJob {
    message_id: u16,
    ctx: u8,
    collector: dicom_file::Collector,
    /// File names under DICOM_STORE_DIR, taken once when the query starts.
    /// Names, not inodes: an inode freed by an operator `rm` mid-query
    /// could be reused by a file outside the store.
    names: Vec<([u8; fs::MAX_NAME_LEN], u8)>,
    /// `names` has been filled.  The directory walk is file-system access,
    /// so it waits for a pump origin where that is legal (FILE SYSTEM
    /// ACCESS in the module header) instead of running when the identifier
    /// arrives.
    listed: bool,
    next: usize,
    /// Files that were not readable Part 10 Implicit VR objects.
    skipped: u32,
    /// Scratch for a file's first bytes (dicom_file::META_PREFIX_LEN).
    prefix: Vec<u8>,
    /// C-CANCEL-RQ received: answered once the queued responses are out.
    cancelled: bool,
    /// The query's DataRead row is written: once, before the first match
    /// leaves, so a peer that drops the connection cannot avoid it.
    audited: bool,
}

/// One C-GET in progress: search the store, then one C-STORE per object.
struct GetJob {
    message_id: u16,
    ctx: u8,
    query: dicom_file::Query,
    names: Vec<([u8; fs::MAX_NAME_LEN], u8)>,
    listed: bool,
    next: usize,
    prefix: Vec<u8>,
    found: Vec<FoundObject>,
    /// Next entry of `found` to send.
    sent: usize,
    current: Option<Outgoing>,
    /// Message ID of the C-STORE-RQ in flight.
    sub_id: u16,
    ops: dicom::SubOps,
    failed: Vec<Vec<u8>>,
    cancelled: bool,
}

/// A stored object that matches a C-GET.
struct FoundObject {
    name: ([u8; fs::MAX_NAME_LEN], u8),
    /// `dicom::STORAGE_CLASSES` / `STORAGE_SYNTAXES` positions from the
    /// file header; `None` = an object this listener would not store today.
    class: Option<usize>,
    syntax: Option<usize>,
    dataset_off: u64,
    size: u64,
    sop: Vec<u8>,
    /// The file was removed and another object took its name since the
    /// search (`mark_replaced`).
    replaced: bool,
}

/// The object of a C-GET being sent.
struct Outgoing {
    path: String,
    ctx: u8,
    off: u64,
    size: u64,
    /// As `FoundObject::replaced`.
    replaced: bool,
}

impl DicomScpConn {
    const fn new() -> Self {
        Self {
            active: false,
            conn_idx: 0,
            tcp_serial: 0,
            tls: tls::TlsSession::empty(),
            session: session::SessionBinding::new(),
            idle_polls: 0,
            src_ip: [0; 4],
            rx_buf: Vec::new(),
            associated: false,
            accepted: [AcceptedCtx::NONE; MAX_ACCEPTED_CONTEXTS],
            accepted_count: 0,
            cmd_buf: Vec::new(),
            pending_store: None,
            pending_store_ctx: 0,
            data_buf: Vec::new(),
            data_overflow: false,
            spooled: 0,
            spool_cmp: None,
            spool_stale: true,
            close_after_flush: false,
            store_hdr_len: 0,
            store_ready: false,
            called_ae: [b' '; 16],
            peer_max_pdu: 0,
            skip_data: false,
            pending_find: None,
            pending_find_ctx: 0,
            find_buf: Vec::new(),
            find_overflow: false,
            find_job: None,
            get_job: None,
            out: med_chan::OutBuf::new(),
        }
    }

    /// A C-FIND or C-GET is running or its messages are still draining.
    fn find_busy(&self) -> bool {
        self.find_job.is_some() || self.get_job.is_some() || !self.out.is_idle()
    }

    fn reset(&mut self) {
        self.active = false;
        self.tls.reset();
        self.session.reset();
        self.idle_polls = 0;
        self.src_ip = [0; 4];
        self.rx_buf = Vec::new();
        self.associated = false;
        self.accepted = [AcceptedCtx::NONE; MAX_ACCEPTED_CONTEXTS];
        self.accepted_count = 0;
        self.cmd_buf = Vec::new();
        self.pending_store = None;
        self.pending_store_ctx = 0;
        self.data_buf = Vec::new();
        self.data_overflow = false;
        // The file is removed on the next poll that may touch EFS2.
        self.spool_stale |= self.spooled > 0;
        self.spooled = 0;
        self.spool_cmp = None;
        self.close_after_flush = false;
        self.store_hdr_len = 0;
        self.store_ready = false;
        self.called_ae = [b' '; 16];
        self.peer_max_pdu = 0;
        self.skip_data = false;
        self.pending_find = None;
        self.pending_find_ctx = 0;
        // Identifier, collected matches and queued responses are PHI:
        // dropped with the association (OutBuf zeroes its bytes).
        self.find_buf = Vec::new();
        self.find_overflow = false;
        self.find_job = None;
        self.get_job = None;
        self.out.reset();
    }
}

// ── Global Server State ─────────────────────────────────────────────────────

struct DicomScpServerState {
    running: bool,
    port: u16,
    server: net::TcpServer,
    conns: [DicomScpConn; MAX_DICOM_CONNS],
    /// Cumulative counters (operator-visible via `medical dicom status`;
    /// wrap-around at u64 is a non-event).
    associations_accepted: u64,
    associations_rejected: u64,
    echoes_answered: u64,
    stores_ok: u64,
    stores_failed: u64,
    aborts_sent: u64,
    finds_answered: u64,
    finds_refused: u64,
}

impl DicomScpServerState {
    const fn new() -> Self {
        Self {
            running: false,
            port: DICOM_SCP_PORT,
            server: net::TcpServer::new(DICOM_SCP_PORT),
            conns: [
                DicomScpConn::new(),
                DicomScpConn::new(),
                DicomScpConn::new(),
                DicomScpConn::new(),
            ],
            associations_accepted: 0,
            associations_rejected: 0,
            echoes_answered: 0,
            stores_ok: 0,
            stores_failed: 0,
            aborts_sent: 0,
            finds_answered: 0,
            finds_refused: 0,
        }
    }
}

static mut DICOM_SCP_SERVER: DicomScpServerState = DicomScpServerState::new();

unsafe fn dicom_scp_server() -> &'static mut DicomScpServerState {
    &mut DICOM_SCP_SERVER
}

// ── Public API ──────────────────────────────────────────────────────────────

/// Initialize the DICOM SCP listener on port 11112.  Returns false when the
/// network stack is unavailable.
///
/// Unlike mllpd there is no plaintext gate to probe (dicom.rs carries no
/// HIPAA plaintext API): this listener is TLS-only by construction — the
/// only socket it registers speaks TLS 1.3 records (HIPAA §164.312(e)(1)).
pub fn init() -> bool {
    if !net::is_up() {
        return false;
    }

    unsafe {
        let s = dicom_scp_server();
        s.port = DICOM_SCP_PORT;
        s.server.listen_port = DICOM_SCP_PORT;
        net::register_server(&mut s.server);
        s.running = true;
    }

    logging::log_network(
        metrics::uptime_ticks(),
        "dicomscp",
        "service-init",
        "0.0.0.0:11112",
        logging::LogOutcome::Success,
        "tls13-mtls-required",
    );

    true
}

/// Set by a poll that moved bytes of an object under way (see `poll_burst`).
static BULK_ACTIVITY: AtomicBool = AtomicBool::new(false);
/// This poll is an extra one: it does not count towards the idle timeout,
/// which is measured in the pump's own passes.
static IN_BURST: AtomicBool = AtomicBool::new(false);

/// True when the last poll moved bytes of an object; clears the mark.
///
/// The main loop pumps at 20 Hz and a TCP window is 64 KiB, so without the
/// burst in `svc` no transfer passes 1.3 MB/s whatever the network does
/// (QEMU 2026-12-22: core 0 idle 91 % of the time, a gigabyte = 15 minutes).
pub fn take_bulk_activity() -> bool {
    BULK_ACTIVITY.swap(false, Ordering::Relaxed)
}

/// One extra listener pass inside a transfer burst.
pub fn poll_burst() {
    IN_BURST.store(true, Ordering::Relaxed);
    poll();
    IN_BURST.store(false, Ordering::Relaxed);
}

/// Stop the DICOM SCP listener and tear down live associations.
pub fn stop() {
    unsafe {
        let s = dicom_scp_server();
        s.running = false;
        for i in 0..MAX_DICOM_CONNS {
            if s.conns[i].active {
                net::tcp_close(&mut s.server, s.conns[i].conn_idx);
                s.conns[i].reset();
            }
        }
    }
}

/// True when the listener is registered and accepting (for CLI status).
pub fn is_running() -> bool {
    unsafe { dicom_scp_server().running }
}

/// TCP port the listener is bound to (for CLI status).
pub fn port() -> u16 {
    unsafe { dicom_scp_server().port }
}

/// Number of currently active (accepted, not-yet-closed) connections.
pub fn active_conn_count() -> usize {
    unsafe { dicom_scp_server().conns.iter().filter(|c| c.active).count() }
}

/// Number of connections with an established DICOM association.
pub fn association_count() -> usize {
    unsafe {
        dicom_scp_server()
            .conns
            .iter()
            .filter(|c| c.active && c.associated)
            .count()
    }
}

/// Cumulative accepted associations since boot (for CLI status).
pub fn total_associations() -> u64 {
    unsafe { dicom_scp_server().associations_accepted }
}

/// Cumulative successfully stored data sets since boot (for CLI status).
pub fn total_stores() -> u64 {
    unsafe { dicom_scp_server().stores_ok }
}

/// Cumulative C-FIND queries answered with a final Success since boot.
pub fn total_finds() -> u64 {
    unsafe { dicom_scp_server().finds_answered }
}

/// Poll the DICOM SCP listener (call periodically from the service task).
pub fn poll() {
    unsafe {
        let s = dicom_scp_server();
        if !s.running {
            return;
        }

        // ── Accept new connections ──────────────────────────────────────
        for tcp_idx in 0..net::MAX_TCP_CONNS {
            let conn = &s.server.conns[tcp_idx];
            if conn.state != net::TcpState::Established {
                continue;
            }

            // Already assigned to a DICOM slot?
            if s.conns.iter().any(|c| c.active && c.conn_idx == tcp_idx) {
                continue;
            }

            let peer_ip = s.server.conns[tcp_idx].remote_ip;

            // Per-IP connection limit.
            let ip_count = s
                .conns
                .iter()
                .filter(|c| c.active && c.src_ip == peer_ip)
                .count();
            if ip_count >= MAX_CONNS_PER_SOURCE_IP {
                net::tcp_close(&mut s.server, tcp_idx);
                logging::log_network(
                    metrics::uptime_ticks(),
                    "dicomscp",
                    "connection-rejected",
                    "per-ip-limit",
                    logging::LogOutcome::Denied,
                    "too-many-connections-from-ip",
                );
                continue;
            }

            let Some(slot) = s.conns.iter().position(|c| !c.active) else {
                net::tcp_close(&mut s.server, tcp_idx);
                logging::log_network(
                    metrics::uptime_ticks(),
                    "dicomscp",
                    "connection-rejected",
                    "capacity",
                    logging::LogOutcome::Denied,
                    "max-connections-reached",
                );
                continue;
            };

            s.conns[slot].active = true;
            s.conns[slot].conn_idx = tcp_idx;
            s.conns[slot].tcp_serial = s.server.conns[tcp_idx].accepted;
            s.conns[slot].src_ip = peer_ip;
            s.conns[slot].tls.reset();

            logging::log_network(
                metrics::uptime_ticks(),
                "dicomscp",
                "connection-accepted",
                "tcp-session",
                logging::LogOutcome::Success,
                "tls-handshake-pending",
            );
        }

        // ── Service active connections ──────────────────────────────────
        for ci in 0..MAX_DICOM_CONNS {
            // The rest of an object whose association ended early (at boot:
            // before a power cut).  Patient data, so it is not left behind.
            if s.conns[ci].spool_stale
                && s.conns[ci].spooled == 0
                && crate::kernel::svc::listener_fs_legal()
                && fs::resolve_path("/").is_ok()
            {
                let _ = fs::delete_path(&spool_path(ci));
                s.conns[ci].spool_stale = false;
            }
            if !s.conns[ci].active {
                continue;
            }
            service_conn(s, ci);
        }
    }
}

// ── Per-connection service ──────────────────────────────────────────────────

/// Move received TCP bytes into TLS, up to RX_FEED_LIMIT unread plaintext.
/// Returns how many were moved.
fn feed_tls(s: &mut DicomScpServerState, ci: usize) -> usize {
    let tcp = &mut s.server.conns[s.conns[ci].conn_idx];
    let mut fed = 0;
    while tcp.rx_available() > 0 && s.conns[ci].tls.rx_len <= RX_FEED_LIMIT {
        let mut buf = [0u8; 512];
        let n = tcp.rx_pop(&mut buf);
        if n == 0 {
            break;
        }
        s.conns[ci].tls.feed_data(&buf[..n]);
        s.conns[ci].idle_polls = 0;
        fed += n;
    }
    if fed > 0 && (s.conns[ci].spooled > 0 || !s.conns[ci].data_buf.is_empty()) {
        BULK_ACTIVITY.store(true, Ordering::Relaxed);
    }
    fed
}

unsafe fn service_conn(s: &mut DicomScpServerState, ci: usize) {
    let tcp_idx = s.conns[ci].conn_idx;

    // TCP session gone (FIN/RST or layer-3 teardown)?
    if !s.server.conns[tcp_idx].is_live(s.conns[ci].tcp_serial) {
        s.conns[ci].reset();
        return;
    }

    // ── RX pump: TCP → TLS record processor (feed_data reassembles records
    // across pops; see tls.rs note of 2026-09-13). ────────────────────────
    // Stop while one more feed could still pass RX_HARD_CAP: a fast sender's
    // backlog in the TCP ring ended the session with a fatal internal_error
    // (QEMU, 2026-12-22).  The rest waits in the ring for the next poll.
    let mut fed = feed_tls(s, ci);

    // ── TX flush: TLS ciphertext → TCP ──────────────────────────────────
    if s.conns[ci].tls.tx_len > 0 {
        let n = s.server.conns[tcp_idx].tx_push(&s.conns[ci].tls.tx_buf[..s.conns[ci].tls.tx_len]);
        if n > 0 {
            let tls_session = &mut s.conns[ci].tls;
            let remaining = tls_session.tx_len - n;
            if remaining > 0 {
                tls_session.tx_buf.copy_within(n..tls_session.tx_len, 0);
            }
            tls_session.tx_len = remaining;
        }
    }

    // ── Deferred close: a terminal PDU (RJ/ABORT/RELEASE-RP) was queued ─
    //
    // Close only once the TLS queue AND the TCP queue have drained so the
    // peer receives the verdict; a peer that stops reading is reaped by the
    // idle timeout below.
    if s.conns[ci].close_after_flush
        && s.conns[ci].out.is_idle()
        && s.conns[ci].tls.tx_len == 0
        && s.server.conns[tcp_idx].tx_pending() == 0
    {
        net::tcp_close(&mut s.server, tcp_idx);
        s.conns[ci].reset();
        return;
    }

    // ── Revocation sweep: terminate live sessions whose mTLS identity is
    //    now revoked (same sweep as mllpd.rs / https.rs). ────────────────
    if s.conns[ci].tls.state == tls::TlsState::Established && s.conns[ci].tls.client_cert_verified {
        // 2026-12-01: legacy revoke table + trust-bundle client policy.
        if tls::session_is_revoked(&s.conns[ci].tls) {
            net::tcp_close(&mut s.server, tcp_idx);
            s.conns[ci].reset();
            logging::log_security(
                metrics::uptime_ticks(),
                "dicomscp",
                "session-revoked",
                "mtls-identity",
                logging::LogOutcome::Denied,
                "session-terminated-revoked-cert",
            );
            return;
        }
    }

    // ── mTLS mandatory gate ─────────────────────────────────────────────
    //
    // The TLS handshake does NOT reject absent/unpinned client certificates
    // (documented in tls.rs); the application layer must refuse them.  For
    // PHI-bearing DICOM there is no anonymous mode — an established session
    // without a verified client certificate is denied and closed before any
    // application data is touched (HIPAA §164.312(a)(1) / (d)).
    if s.conns[ci].tls.state == tls::TlsState::Established && !s.conns[ci].tls.client_cert_verified
    {
        net::tcp_close(&mut s.server, tcp_idx);
        s.conns[ci].reset();
        logging::log_auth(
            metrics::uptime_ticks(),
            "dicomscp",
            "access-denied",
            "dicom-tls:11112",
            logging::LogOutcome::Denied,
            "client-cert-required",
        );
        audit_dicom_event(
            AuditAction::AuthFailure,
            "dicom_association",
            AuditResult::Denied,
            None,
        );
        return;
    }

    // ── Zero-trust session binding for the verified mTLS identity ───────
    //
    // Bind once at handshake completion and fail closed if the identity
    // drifts mid-session.  As with mllpd there is no RBAC dispatch behind
    // this listener (the only operations are C-ECHO/C-STORE responses), so
    // no auth::session token is minted — the binding exists purely to pin
    // the connection to the handshake identity.
    if s.conns[ci].tls.state == tls::TlsState::Established && s.conns[ci].tls.client_cert_verified {
        let id_len = s.conns[ci].tls.client_identity_len;
        if id_len > 0 && id_len <= session::MAX_IDENTITY_BYTES {
            let mut peer_id = [0u8; session::MAX_IDENTITY_BYTES];
            peer_id[..id_len].copy_from_slice(&s.conns[ci].tls.client_identity[..id_len]);
            if !s.conns[ci].session.is_bound() {
                if s.conns[ci]
                    .session
                    .bind(&peer_id[..id_len], metrics::uptime_ticks())
                {
                    logging::log_security(
                        metrics::uptime_ticks(),
                        "dicomscp",
                        "session-bound",
                        "mtls-identity",
                        logging::LogOutcome::Success,
                        "identity-bound-to-session",
                    );
                }
            } else if !s.conns[ci].session.matches(&peer_id[..id_len]) {
                net::tcp_close(&mut s.server, tcp_idx);
                s.conns[ci].reset();
                logging::log_security(
                    metrics::uptime_ticks(),
                    "dicomscp",
                    "session-invalidated",
                    "mtls-identity",
                    logging::LogOutcome::Denied,
                    "session-identity-mismatch",
                );
                return;
            }
        }
    }

    // ── Application data: TLS plaintext → PDU reassembly → DIMSE ────────
    //
    // Only serviced for fully established + verified sessions; the mTLS
    // gate above closes everything else first (defense in depth).  Once a
    // terminal PDU is queued (close_after_flush) no further input is
    // consumed — the connection only waits for the TX drain.
    if s.conns[ci].tls.state == tls::TlsState::Established
        && s.conns[ci].tls.client_cert_verified
        && !s.conns[ci].close_after_flush
    {
        let mut app_buf = [0u8; APP_READ_CHUNK];
        loop {
            // A full chunk of an object waits for a poll that may write it;
            // the sender is held by its TCP window meanwhile, and the idle
            // timer must not count our wait.
            if s.conns[ci].data_buf.len() >= SPOOL_CHUNK && !crate::kernel::svc::listener_fs_legal()
            {
                s.conns[ci].idle_polls = 0;
                break;
            }
            let mut n = s.conns[ci].tls.read_app_data(&mut app_buf);
            if n == 0 && fed < RX_POLL_BUDGET {
                let more = feed_tls(s, ci);
                fed += more;
                // The session can end on a record fed here.
                if more == 0 || s.conns[ci].tls.state != tls::TlsState::Established {
                    break;
                }
                n = s.conns[ci].tls.read_app_data(&mut app_buf);
                if n == 0 {
                    continue; // an incomplete record
                }
            }
            if n == 0 {
                break;
            }
            s.conns[ci].idle_polls = 0;

            // Append to the PDU reassembly buffer (streaming; PDUs arrive
            // in 4096 B TLS plaintext chunks).
            if s.conns[ci].rx_buf.len() + n > RX_BUF_CAP {
                // Peer exceeded the negotiated PDU ceiling without
                // completing a PDU — protocol violation / slow-loris.
                abort_conn(s, ci, dicom::ABORT_REASON_INVALID_PDU_PARAMETER);
                audit_dicom_event(AuditAction::NetDeny, "dicom_pdu", AuditResult::Denied, None);
                break;
            }
            if s.conns[ci].rx_buf.try_reserve(n).is_err() {
                if oom_close(s, ci, "rx-buf") {
                    return;
                }
                break;
            }
            s.conns[ci].rx_buf.extend_from_slice(&app_buf[..n]);

            // Extract and dispatch every complete PDU.
            loop {
                // Enforce the negotiated cap on the DECLARED length as soon
                // as the 6-byte header is present (decode_pdu's own ceiling
                // is the library-wide 16 MiB, far above our 64 KiB).
                if s.conns[ci].rx_buf.len() >= 6 {
                    let declared = u32::from_be_bytes([
                        s.conns[ci].rx_buf[2],
                        s.conns[ci].rx_buf[3],
                        s.conns[ci].rx_buf[4],
                        s.conns[ci].rx_buf[5],
                    ]);
                    if declared > SCP_MAX_PDU_LEN {
                        abort_conn(s, ci, dicom::ABORT_REASON_INVALID_PDU_PARAMETER);
                        audit_dicom_event(
                            AuditAction::NetDeny,
                            "dicom_pdu",
                            AuditResult::Denied,
                            None,
                        );
                        break;
                    }
                }
                // `map` to an owned (type, consumed) so the rx_buf borrow
                // ends before the drain below.
                let frame = dicom::decode_pdu(&s.conns[ci].rx_buf).map(|(t, _b, c)| (t, c));
                match frame {
                    Ok((_pdu_type, consumed)) => {
                        let mut pdu: Vec<u8> = Vec::new();
                        if pdu.try_reserve_exact(consumed).is_err() {
                            if oom_close(s, ci, "pdu-copy") {
                                return;
                            }
                            break;
                        }
                        pdu.extend_from_slice(&s.conns[ci].rx_buf[..consumed]);
                        s.conns[ci].rx_buf.drain(..consumed);
                        if !handle_pdu(s, ci, &pdu) {
                            // Hard-closed inside (OOM) — slot already reset.
                            return;
                        }
                        if s.conns[ci].close_after_flush {
                            // Terminal PDU queued; ignore any trailing bytes.
                            s.conns[ci].rx_buf.clear();
                            break;
                        }
                    }
                    // Header incomplete or body incomplete: wait for more
                    // TLS plaintext on the next read.
                    Err(dicom::DicomError::TooShort) | Err(dicom::DicomError::Truncated) => break,
                    // Oversize (> 16 MiB declared) or length inconsistency.
                    Err(_) => {
                        abort_conn(s, ci, dicom::ABORT_REASON_INVALID_PDU_PARAMETER);
                        audit_dicom_event(
                            AuditAction::NetDeny,
                            "dicom_pdu",
                            AuditResult::Denied,
                            None,
                        );
                        break;
                    }
                }
            }
            if s.conns[ci].close_after_flush {
                break;
            }
        }
    }

    // ── C-FIND (2026-12-12): match a few stored objects, then feed one
    //    chunk of queued responses to TLS (the TX flush above empties
    //    `tx_buf` between polls).  A running query is activity: the idle
    //    timer must not reap an association that is waiting for us. ───────
    if s.conns[ci].tls.state == tls::TlsState::Established && s.conns[ci].tls.client_cert_verified {
        // A complete C-STORE object that arrived on a poll where EFS2 was
        // off limits: write it now if this poll may.
        if s.conns[ci].store_ready {
            s.conns[ci].idle_polls = 0;
            if crate::kernel::svc::listener_fs_legal() && !finish_store(s, ci) {
                return;
            }
        }
        if s.conns[ci].find_job.is_some() {
            // Only while the search is ours to advance: queued matches count
            // as progress when the peer takes them (below), or a peer that
            // stops reading would hold this slot for good.
            if s.conns[ci].out.is_idle() {
                s.conns[ci].idle_polls = 0;
            }
            if !step_find(s, ci) {
                return;
            }
        }
        if s.conns[ci].get_job.is_some() && !step_get(s, ci) {
            return;
        }
        let c = &mut s.conns[ci];
        if !c.out.is_idle() {
            // Progress holds the idle timer, waiting does not: a peer that
            // stopped reading is reaped (2026-12-23).
            if let Some(chunk) = c.out.next_chunk(c.tls.tx_space()) {
                c.idle_polls = 0;
                if c.get_job.is_some() {
                    BULK_ACTIVITY.store(true, Ordering::Relaxed);
                }
                let n = chunk.len();
                c.tls.send_app_data(chunk);
                c.out.advance(n);
            }
        }
    }

    // ── Idle timeout ────────────────────────────────────────────────────
    if !IN_BURST.load(Ordering::Relaxed) {
        s.conns[ci].idle_polls += 1;
    }
    if s.conns[ci].idle_polls > IDLE_TIMEOUT_POLLS {
        net::tcp_close(&mut s.server, tcp_idx);
        s.conns[ci].reset();
        logging::log_network(
            metrics::uptime_ticks(),
            "dicomscp",
            "connection-timeout",
            "idle",
            logging::LogOutcome::Info,
            "session-timeout",
        );
    }
}

// ── PDU dispatch ────────────────────────────────────────────────────────────

/// Handle one complete UL PDU.  Returns false only when the connection was
/// hard-closed internally (heap pressure) and the caller must stop touching
/// the slot; graceful closes are deferred via `close_after_flush`.
unsafe fn handle_pdu(s: &mut DicomScpServerState, ci: usize, pdu: &[u8]) -> bool {
    let tick = metrics::uptime_ticks();
    let pdu_type = pdu[0];
    let body = &pdu[6..];

    if !s.conns[ci].associated {
        if pdu_type != dicom::PDU_A_ASSOCIATE_RQ {
            // P-DATA-TF (or anything else) before association.
            abort_conn(s, ci, dicom::ABORT_REASON_UNEXPECTED_PDU);
            logging::log_security(
                tick,
                "dicomscp",
                "protocol-violation",
                "pdu-before-association",
                logging::LogOutcome::Denied,
                "abort-sent",
            );
            audit_dicom_event(AuditAction::NetDeny, "dicom_pdu", AuditResult::Denied, None);
            return true;
        }
        return handle_associate_rq(s, ci, body);
    }

    // A release (or anything but P-DATA / the peer's own abort) while a
    // C-FIND is still being answered: its reply would land inside a queued
    // response PDU.  A peer must wait for the final C-FIND-RSP or cancel.
    if s.conns[ci].find_busy() && pdu_type != dicom::PDU_P_DATA_TF && pdu_type != dicom::PDU_A_ABORT
    {
        return busy_close(s, ci);
    }

    match pdu_type {
        dicom::PDU_P_DATA_TF => handle_pdata(s, ci, body),
        dicom::PDU_A_RELEASE_RQ => {
            // Graceful release (PS3.8 §9.3.6/9.3.7): RP then close.
            let rp = dicom::build_release_rp();
            s.conns[ci].tls.send_app_data(&rp);
            s.conns[ci].close_after_flush = true;
            logging::log_network(
                tick,
                "dicomscp",
                "association-released",
                "a-release-rq",
                logging::LogOutcome::Success,
                "release-rp-sent",
            );
            audit_dicom_event(
                AuditAction::SessionExpired,
                "dicom_association",
                AuditResult::Success,
                None,
            );
            true
        }
        dicom::PDU_A_ABORT => {
            // Peer-initiated abort: nothing to acknowledge, close now.
            let tcp_idx = s.conns[ci].conn_idx;
            net::tcp_close(&mut s.server, tcp_idx);
            s.conns[ci].reset();
            logging::log_security(
                tick,
                "dicomscp",
                "association-aborted",
                "peer-a-abort",
                logging::LogOutcome::Info,
                "connection-closed",
            );
            audit_dicom_event(
                AuditAction::SessionRevoked,
                "dicom_association",
                AuditResult::Success,
                None,
            );
            false
        }
        dicom::PDU_A_ASSOCIATE_RQ => {
            // Duplicate association request on a live association.
            abort_conn(s, ci, dicom::ABORT_REASON_UNEXPECTED_PDU);
            audit_dicom_event(AuditAction::NetDeny, "dicom_pdu", AuditResult::Denied, None);
            true
        }
        _ => {
            abort_conn(s, ci, dicom::ABORT_REASON_UNRECOGNIZED_PDU);
            audit_dicom_event(AuditAction::NetDeny, "dicom_pdu", AuditResult::Denied, None);
            true
        }
    }
}

/// Handle an inbound A-ASSOCIATE-RQ: parse → RJ on structural failure, else
/// AC with per-context verdicts from the SCP negotiation policy.
unsafe fn handle_associate_rq(s: &mut DicomScpServerState, ci: usize, body: &[u8]) -> bool {
    let tick = metrics::uptime_ticks();

    let rq = match dicom::parse_associate_rq(body) {
        Ok(r) => r,
        Err(e) => {
            let rj = dicom::build_associate_rj(dicom::RJ_REASON_NO_REASON_GIVEN);
            s.conns[ci].tls.send_app_data(&rj);
            s.conns[ci].close_after_flush = true;
            s.associations_rejected += 1;
            logging::log_security(
                tick,
                "dicomscp",
                "association-rejected",
                parse_err_reason(e),
                logging::LogOutcome::Denied,
                "malformed-associate-rq",
            );
            audit_dicom_event(
                AuditAction::AuthFailure,
                "dicom_association",
                AuditResult::Denied,
                None,
            );
            return true;
        }
    };

    if rq.protocol_version != 1 {
        let rj = dicom::build_associate_rj(dicom::RJ_REASON_PROTOCOL_VERSION_NOT_SUPPORTED);
        s.conns[ci].tls.send_app_data(&rj);
        s.conns[ci].close_after_flush = true;
        s.associations_rejected += 1;
        logging::log_security(
            tick,
            "dicomscp",
            "association-rejected",
            "protocol-version",
            logging::LogOutcome::Denied,
            "unsupported-protocol-version",
        );
        audit_dicom_event(
            AuditAction::AuthFailure,
            "dicom_association",
            AuditResult::Denied,
            None,
        );
        return true;
    }

    // Per-context negotiation (policy documented in the module header).
    let mut replies: Vec<dicom::PresContextReply<'_>> = Vec::new();
    let mut accepted = [AcceptedCtx::NONE; MAX_ACCEPTED_CONTEXTS];
    let mut accepted_count = 0usize;
    for pc in &rq.pres_contexts {
        let (mut result, mut ts_accepted) = dicom::negotiate_pres_context(pc);
        // The worklist is served from the HL7 order store; a build without
        // the MLLP listener has none and does not offer it.
        // Exam reports are kept in the same store.
        if (pc.abstract_syntax == dicom::SOP_MODALITY_WORKLIST_FIND
            || pc.abstract_syntax == dicom::SOP_MPPS)
            && !cfg!(feature = "mllp")
        {
            result = dicom::PC_ABSTRACT_SYNTAX_NOT_SUPPORTED;
            ts_accepted = None;
        }
        // Rejected contexts still carry a transfer-syntax sub-item in the
        // AC (PS3.8 §9.3.3.2); echo the peer's first proposal.
        let ts = ts_accepted.unwrap_or(pc.transfer_syntaxes[0].as_str());
        if result == dicom::PC_ACCEPTANCE && accepted_count < MAX_ACCEPTED_CONTEXTS {
            let kind = if pc.abstract_syntax == dicom::SOP_VERIFICATION {
                SOP_KIND_VERIFICATION
            } else if pc.abstract_syntax == dicom::SOP_STUDY_ROOT_FIND {
                SOP_KIND_STUDY_ROOT_FIND
            } else if pc.abstract_syntax == dicom::SOP_MODALITY_WORKLIST_FIND {
                SOP_KIND_WORKLIST_FIND
            } else if pc.abstract_syntax == dicom::SOP_STUDY_ROOT_GET {
                SOP_KIND_STUDY_ROOT_GET
            } else if pc.abstract_syntax == dicom::SOP_MPPS {
                SOP_KIND_MPPS
            } else {
                SOP_KIND_STORAGE
            };
            let class = dicom::storage_class_index(&pc.abstract_syntax);
            accepted[accepted_count] = AcceptedCtx {
                id: pc.id,
                kind,
                // Both tables are far shorter than 256.
                syntax: dicom::STORAGE_SYNTAXES
                    .iter()
                    .position(|t| *t == ts)
                    .unwrap_or(0) as u8,
                class: class.unwrap_or(0) as u8,
                peer_scp: rq.roles.iter().any(|r| r.scp && Some(r.class) == class),
            };
            accepted_count += 1;
        }
        replies.push(dicom::PresContextReply {
            id: pc.id,
            result,
            transfer_syntax: ts,
        });
    }

    // 2026-12-12: the AC names the implementation (sub-items 0x52/0x55,
    // PS3.7 §D.3.3.2) — the same identity stored files carry in group 0002.
    match dicom::build_associate_ac_ident(
        &rq.called_ae,
        &rq.calling_ae,
        &replies,
        SCP_MAX_PDU_LEN,
        dicom_file::IMPLEMENTATION_CLASS_UID,
        dicom_file::IMPLEMENTATION_VERSION_NAME,
        &rq.roles,
    ) {
        Ok(ac) => {
            s.conns[ci].tls.send_app_data(&ac);
            s.conns[ci].associated = true;
            s.conns[ci].called_ae = rq.called_ae;
            s.conns[ci].peer_max_pdu = rq.max_pdu_length;
            s.conns[ci].accepted = accepted;
            s.conns[ci].accepted_count = accepted_count;
            s.associations_accepted += 1;
            // The calling AE title is a self-asserted device label (ops
            // correlation), not PHI — safe to log.
            logging::log_network(
                tick,
                "dicomscp",
                "association-established",
                dicom::ae_title_str(&rq.calling_ae),
                logging::LogOutcome::Success,
                if accepted_count > 0 {
                    "contexts-accepted"
                } else {
                    "all-contexts-rejected"
                },
            );
            audit_dicom_event(
                AuditAction::SessionCreated,
                "dicom_association",
                AuditResult::Success,
                None,
            );
        }
        Err(_) => {
            // Heap pressure while building the AC — mllpd-pattern hard close.
            return oom_close(s, ci, "associate-ac");
        }
    }
    true
}

// ── P-DATA-TF / DIMSE handling ──────────────────────────────────────────────

/// Process the PDV stream of one P-DATA-TF PDU body.
///
/// PDV layout (PS3.8 §9.3.5.1): item-length(4 BE, covers the following
/// fields) + presentation-context-id(1) + message-control-header(1: bit0
/// command/data, bit1 last-fragment) + value.  Command and data reassembly
/// is streaming across PDVs and PDUs.
unsafe fn handle_pdata(s: &mut DicomScpServerState, ci: usize, body: &[u8]) -> bool {
    let mut pos = 0usize;
    while pos < body.len() {
        if body.len() - pos < 6 {
            abort_conn(s, ci, dicom::ABORT_REASON_INVALID_PDU_PARAMETER);
            return true;
        }
        let pdv_len =
            u32::from_be_bytes([body[pos], body[pos + 1], body[pos + 2], body[pos + 3]]) as usize;
        if pdv_len < 2 {
            abort_conn(s, ci, dicom::ABORT_REASON_INVALID_PDU_PARAMETER);
            return true;
        }
        let Some(pdv_end) = pos.checked_add(4).and_then(|p| p.checked_add(pdv_len)) else {
            abort_conn(s, ci, dicom::ABORT_REASON_INVALID_PDU_PARAMETER);
            return true;
        };
        if pdv_end > body.len() {
            abort_conn(s, ci, dicom::ABORT_REASON_INVALID_PDU_PARAMETER);
            return true;
        }
        let ctx = body[pos + 4];
        let flags = body[pos + 5];
        let data = &body[pos + 6..pdv_end];
        let is_command = flags & 0x01 != 0;
        let is_last = flags & 0x02 != 0;

        // The PDV's presentation context must be one we accepted.
        let Some(kind) = lookup_context(s, ci, ctx) else {
            abort_conn(s, ci, dicom::ABORT_REASON_UNEXPECTED_PDU);
            audit_dicom_event(AuditAction::NetDeny, "dicom_pdv", AuditResult::Denied, None);
            return true;
        };

        if is_command {
            if !handle_command_pdv(s, ci, ctx, kind, data, is_last) {
                return false;
            }
        } else if !handle_data_pdv(s, ci, data, is_last) {
            return false;
        }

        // A handler may have queued an abort — stop consuming this PDU.
        if s.conns[ci].close_after_flush {
            return true;
        }
        pos = pdv_end;
    }
    true
}

/// Accumulate one command PDV fragment; on the last fragment parse the
/// command set and dispatch C-ECHO-RQ / C-STORE-RQ.
unsafe fn handle_command_pdv(
    s: &mut DicomScpServerState,
    ci: usize,
    ctx: u8,
    kind: u8,
    data: &[u8],
    is_last: bool,
) -> bool {
    let tick = metrics::uptime_ticks();

    // A new command while a C-STORE data set (or a C-FIND identifier) is
    // pending is a sequencing violation (PS3.8 §7.3: command and its data
    // set are one flow).
    if s.conns[ci].pending_store.is_some()
        || s.conns[ci].pending_find.is_some()
        || s.conns[ci].skip_data
    {
        abort_conn(s, ci, dicom::ABORT_REASON_UNEXPECTED_PDU);
        audit_dicom_event(
            AuditAction::NetDeny,
            "dicom_dimse",
            AuditResult::Denied,
            None,
        );
        return true;
    }

    if s.conns[ci].cmd_buf.len() + data.len() > CMD_BUF_CAP {
        abort_conn(s, ci, dicom::ABORT_REASON_INVALID_PDU_PARAMETER);
        audit_dicom_event(
            AuditAction::NetDeny,
            "dicom_dimse",
            AuditResult::Denied,
            None,
        );
        return true;
    }
    if s.conns[ci].cmd_buf.try_reserve(data.len()).is_err() {
        return oom_close(s, ci, "cmd-buf");
    }
    s.conns[ci].cmd_buf.extend_from_slice(data);

    if !is_last {
        return true;
    }

    let parsed = dicom::parse_dimse_command(&s.conns[ci].cmd_buf);
    s.conns[ci].cmd_buf.clear();
    let cmd = match parsed {
        Ok(c) => c,
        Err(e) => {
            abort_conn(s, ci, dicom::ABORT_REASON_INVALID_PDU_PARAMETER);
            logging::log_security(
                tick,
                "dicomscp",
                "dimse-parse-denied",
                parse_err_reason(e),
                logging::LogOutcome::Denied,
                "abort-sent",
            );
            audit_dicom_event(
                AuditAction::NetDeny,
                "dicom_dimse",
                AuditResult::Denied,
                None,
            );
            return true;
        }
    };

    // While a C-FIND is being answered the only command with a meaning is
    // C-CANCEL-RQ (no asynchronous operations window is negotiated, so an
    // SCU has one operation outstanding).  Anything else would have its
    // response written into the middle of the queued C-FIND responses.
    if cmd.command_field == dicom::CMD_C_CANCEL_RQ {
        return handle_ccancel(s, ci);
    }
    if cmd.command_field == dicom::CMD_C_STORE_RSP && s.conns[ci].get_job.is_some() {
        return handle_cstore_rsp(s, ci, &cmd);
    }
    if s.conns[ci].find_busy() {
        return busy_close(s, ci);
    }

    let has_data = cmd.command_data_set_type != 0x0101;
    if !dispatch_command(s, ci, ctx, kind, cmd) {
        return false;
    }
    let c = &mut s.conns[ci];
    c.skip_data =
        has_data && c.pending_store.is_none() && c.pending_find.is_none() && !c.close_after_flush;
    true
}

/// Answer a request, or arm the reassembly of the data set it announces.
unsafe fn dispatch_command(
    s: &mut DicomScpServerState,
    ci: usize,
    ctx: u8,
    kind: u8,
    cmd: dicom::DimseCommand,
) -> bool {
    let tick = metrics::uptime_ticks();
    match cmd.command_field {
        dicom::CMD_C_ECHO_RQ => {
            // Lenient on purpose: C-ECHO is answered on any accepted
            // context (some SCUs verify on their storage context); the
            // response is content-free either way.
            let rsp = dicom::build_cecho_rsp(cmd.message_id);
            if send_dimse(s, ci, ctx, &rsp).is_err() {
                return oom_close(s, ci, "cecho-rsp");
            }
            s.echoes_answered += 1;
            logging::log_network(
                tick,
                "dicomscp",
                "c-echo",
                "verification",
                logging::LogOutcome::Success,
                "rsp-success",
            );
            audit_dicom_event(
                AuditAction::DataRead,
                "dicom_cecho",
                AuditResult::Success,
                None,
            );
            true
        }
        dicom::CMD_C_STORE_RQ => handle_cstore_rq(s, ci, ctx, kind, cmd),
        dicom::CMD_C_FIND_RQ
            if kind == SOP_KIND_STUDY_ROOT_FIND || kind == SOP_KIND_WORKLIST_FIND =>
        {
            handle_cfind_rq(s, ci, ctx, cmd, kind)
        }
        dicom::CMD_C_GET_RQ if kind == SOP_KIND_STUDY_ROOT_GET => handle_cget_rq(s, ci, ctx, cmd),
        dicom::CMD_N_CREATE_RQ | dicom::CMD_N_SET_RQ if kind == SOP_KIND_MPPS => {
            handle_exam_rq(s, ci, ctx, cmd)
        }
        _ => {
            // C-MOVE contexts are never accepted, and C-FIND / C-GET are
            // only valid on their own contexts, so anything that reaches
            // here is a protocol violation.
            abort_conn(s, ci, dicom::ABORT_REASON_UNEXPECTED_PDU);
            logging::log_security(
                tick,
                "dicomscp",
                "dimse-unsupported",
                "command-field",
                logging::LogOutcome::Denied,
                "abort-sent",
            );
            audit_dicom_event(
                AuditAction::NetDeny,
                "dicom_dimse",
                AuditResult::Denied,
                None,
            );
            true
        }
    }
}

/// Validate a C-STORE-RQ against the accepted context and arm the data-set
/// reassembly, or answer with the appropriate failure status immediately.
unsafe fn handle_cstore_rq(
    s: &mut DicomScpServerState,
    ci: usize,
    ctx: u8,
    kind: u8,
    cmd: dicom::DimseCommand,
) -> bool {
    // SOP-class binding: the command must name the storage class its
    // context was accepted for.  Anything else is "data set does not
    // match SOP class" (0xA900) — the failure CLASS is all the SCU gets;
    // detail stays in the local audit log.
    if kind != SOP_KIND_STORAGE
        || find_context(s, ci, ctx)
            .and_then(|a| dicom::STORAGE_CLASSES.get(usize::from(a.class)))
            .is_none_or(|class| cmd.affected_sop_class_uid != *class)
    {
        let rsp = dicom::build_cstore_rsp(
            cmd.message_id,
            &cmd.affected_sop_class_uid,
            &cmd.affected_sop_instance_uid,
            dicom::STATUS_ERROR_DATASET_MISMATCH,
        );
        if send_dimse(s, ci, ctx, &rsp).is_err() {
            return oom_close(s, ci, "cstore-rsp");
        }
        s.stores_failed += 1;
        logging::log_security(
            metrics::uptime_ticks(),
            "dicomscp",
            "c-store-denied",
            "sop-class-mismatch",
            logging::LogOutcome::Denied,
            "rsp-0xA900",
        );
        audit_dicom_event(
            AuditAction::DataWrite,
            "dicom_dataset",
            AuditResult::Denied,
            Some(&cmd.affected_sop_instance_uid),
        );
        return true;
    }

    // C-STORE without a data set, or without a SOP Instance UID to file
    // under, is a processing failure (0x0110).  So is a Part 10 header that
    // cannot be built (heap pressure; the UIDs are already charset-checked).
    //
    // 2026-12-12: the stored file is a real Part 10 file.  Its header
    // depends only on the command set and the context (SOP class, SOP
    // instance, negotiated transfer syntax), so it goes into the reassembly buffer NOW and the data set
    // is appended behind it as it arrives: header first, one buffer, one
    // write, exactly as before.
    let header = if cmd.command_data_set_type == 0x0101 || cmd.affected_sop_instance_uid.is_empty()
    {
        None
    } else {
        dicom_file::build_file_meta(
            &cmd.affected_sop_class_uid,
            &cmd.affected_sop_instance_uid,
            // The syntax this context was accepted with: the data set is
            // stored byte for byte, so the file must name its encoding.
            context_ts(s, ci, ctx),
        )
        .ok()
    };
    let Some(header) = header else {
        let rsp = dicom::build_cstore_rsp(
            cmd.message_id,
            &cmd.affected_sop_class_uid,
            &cmd.affected_sop_instance_uid,
            dicom::STATUS_PROCESSING_FAILURE,
        );
        if send_dimse(s, ci, ctx, &rsp).is_err() {
            return oom_close(s, ci, "cstore-rsp");
        }
        s.stores_failed += 1;
        audit_dicom_event(
            AuditAction::DataWrite,
            "dicom_dataset",
            AuditResult::Denied,
            Some(&cmd.affected_sop_instance_uid),
        );
        return true;
    };

    // Arm data-set reassembly; the RSP is sent when the last data PDV
    // fragment arrives.
    s.conns[ci].pending_store = Some(cmd);
    s.conns[ci].pending_store_ctx = ctx;
    s.conns[ci].store_hdr_len = header.len();
    s.conns[ci].data_buf = header;
    s.conns[ci].data_overflow = false;
    true
}

/// Accumulate one data PDV fragment into the pending C-STORE data set; on
/// the last fragment persist to EFS2 and answer with C-STORE-RSP.
unsafe fn handle_data_pdv(
    s: &mut DicomScpServerState,
    ci: usize,
    data: &[u8],
    is_last: bool,
) -> bool {
    // The rest of a request that has been refused already.
    if s.conns[ci].skip_data {
        s.conns[ci].skip_data = !is_last;
        return true;
    }

    // A C-FIND / C-GET identifier, not a C-STORE data set.
    if s.conns[ci].pending_find.is_some() {
        return handle_find_identifier_pdv(s, ci, data, is_last);
    }

    // Data PDVs without a pending C-STORE-RQ — or after the last fragment
    // of one that is still waiting to be written — are a sequencing
    // violation.
    if s.conns[ci].pending_store.is_none() || s.conns[ci].store_ready {
        abort_conn(s, ci, dicom::ABORT_REASON_UNEXPECTED_PDU);
        audit_dicom_event(
            AuditAction::NetDeny,
            "dicom_dimse",
            AuditResult::Denied,
            None,
        );
        return true;
    }

    if !s.conns[ci].data_overflow {
        if s.conns[ci].data_buf.try_reserve(data.len()).is_err() {
            // Heap pressure maps to the same out-of-resources verdict.
            s.conns[ci].data_overflow = true;
            s.conns[ci].data_buf = Vec::new();
        } else {
            s.conns[ci].data_buf.extend_from_slice(data);
            if s.conns[ci].data_buf.len() >= SPOOL_CHUNK && crate::kernel::svc::listener_fs_legal()
            {
                spool_out(&mut s.conns[ci], ci, false);
            }
        }
    }

    if !is_last {
        return true;
    }

    // Last data fragment.  Resolving the store reads and writes EFS2, so it
    // happens now only when this poll runs from a pump origin where that is
    // legal; otherwise the complete object waits in `data_buf` and
    // `service_conn` resolves it on the first legal poll (FILE SYSTEM
    // ACCESS in the module header).  The C-STORE-RSP is sent only then, so
    // the SCU never sees a success for an object that is not on the card.
    if crate::kernel::svc::listener_fs_legal() {
        finish_store(s, ci)
    } else {
        s.conns[ci].store_ready = true;
        true
    }
}

/// Persist the reassembled object of the pending C-STORE and answer it.
/// Called only from a pump origin where file-system access is legal.
unsafe fn finish_store(s: &mut DicomScpServerState, ci: usize) -> bool {
    s.conns[ci].store_ready = false;
    if s.conns[ci].spooled > 0 && !s.conns[ci].data_overflow {
        spool_out(&mut s.conns[ci], ci, true);
    }
    let spool = spool_path(ci);
    let total = s.conns[ci].spooled + s.conns[ci].data_buf.len() as u64;
    let Some(cmd) = s.conns[ci].pending_store.take() else {
        // Unreachable (checked above) — fail closed defensively.
        abort_conn(s, ci, dicom::ABORT_REASON_UNEXPECTED_PDU);
        return true;
    };
    let ctx = s.conns[ci].pending_store_ctx;
    let hdr_len = s.conns[ci].store_hdr_len;
    let encoding = dicom_file::encoding_of(context_ts(s, ci, ctx).as_bytes())
        .unwrap_or(dicom_file::Encoding::Implicit);

    // 2026-12-12: the file header names the SOP class and instance from the
    // COMMAND set.  A data set that names a different one would be stored
    // under an identity it does not have (and answer queries for it), so it
    // is refused as "data set does not match SOP class" (0xA900).  A data
    // set that names none, or that cannot be walked, is stored as before —
    // it is simply not findable by C-FIND.
    let identity_mismatch = !s.conns[ci].data_overflow
        && match if s.conns[ci].spooled > 0 {
            dicom_file::scan_keys_enc(
                StoredFile {
                    path: &spool,
                    len: total,
                    prefix: &[],
                },
                hdr_len as u64,
                encoding,
            )
        } else {
            dicom_file::scan_keys_enc(s.conns[ci].data_buf.as_slice(), hdr_len as u64, encoding)
        } {
            Ok(keys) => {
                let class = keys.get(dicom_file::Key::SopClassUid);
                let inst = keys.get(dicom_file::Key::SopInstanceUid);
                (!class.is_empty() && class != cmd.affected_sop_class_uid.as_bytes())
                    || (!inst.is_empty() && inst != cmd.affected_sop_instance_uid.as_bytes())
            }
            Err(_) => false,
        };

    // Degraded final review I-2 (2026-11-27): while storage is OFF a stored
    // data set would live in RAM only, yet a SUCCESS status tells the
    // modality it was kept — normal PACS workflow then deletes the sender's
    // copy and the study is gone at power-off.  The same persistence
    // decision every refusal uses (`PersistOp::InboundStore`); the answer is
    // C-STORE "Refused: Out of Resources" (0xA700, DICOM PS3.4 Annex B.2.3,
    // Table B.2-1): a failure status, so the sender keeps its copy and
    // retries later.  Refused at the store, not at A-ASSOCIATE, so C-ECHO
    // still verifies the link from the modality while the card is degraded.
    let storage_off = inbound_store_off();
    // A name that is free now and taken after the write: any retrieval that
    // found an earlier, since removed, object there must not read this one.
    let new_name = s
        .conns
        .iter()
        .any(|c| c.get_job.is_some())
        .then(|| store_path(&cmd.affected_sop_instance_uid))
        .filter(|path| fs::stat_path(path).is_err());
    let result = if storage_off || s.conns[ci].data_overflow || identity_mismatch {
        Err(StoreError::Fs) // not looked at: refused below
    } else if s.conns[ci].spooled > 0 {
        match settle_spool(&mut s.conns[ci], &cmd, &spool, total) {
            Some(result) => result,
            None => {
                // Still comparing with the stored object: go on next poll.
                s.conns[ci].pending_store = Some(cmd);
                s.conns[ci].store_ready = true;
                BULK_ACTIVITY.store(true, Ordering::Relaxed);
                return true;
            }
        }
    } else {
        store_dataset(&cmd, &s.conns[ci].data_buf, hdr_len)
    };
    if let (Ok(()), Some(path)) = (&result, &new_name) {
        mark_replaced(s, path);
    }
    let status = if storage_off {
        s.stores_failed += 1;
        logging::log_network(
            metrics::uptime_ticks(),
            "dicomscp",
            "c-store-refused",
            "storage-off",
            logging::LogOutcome::Failure,
            "rsp-0xA700",
        );
        audit_dicom_event(
            AuditAction::DataWrite,
            "dicom_dataset",
            AuditResult::Denied,
            Some(&cmd.affected_sop_instance_uid),
        );
        dicom::STATUS_REFUSED_OUT_OF_RESOURCES
    } else if s.conns[ci].data_overflow {
        s.stores_failed += 1;
        audit_dicom_event(
            AuditAction::DataWrite,
            "dicom_dataset",
            AuditResult::Denied,
            Some(&cmd.affected_sop_instance_uid),
        );
        dicom::STATUS_REFUSED_OUT_OF_RESOURCES
    } else if identity_mismatch {
        s.stores_failed += 1;
        logging::log_security(
            metrics::uptime_ticks(),
            "dicomscp",
            "c-store-denied",
            "dataset-identity-mismatch",
            logging::LogOutcome::Denied,
            "rsp-0xA900",
        );
        audit_dicom_event(
            AuditAction::DataWrite,
            "dicom_dataset",
            AuditResult::Denied,
            Some(&cmd.affected_sop_instance_uid),
        );
        dicom::STATUS_ERROR_DATASET_MISMATCH
    } else {
        match result {
            Ok(()) => {
                s.stores_ok += 1;
                logging::log_network(
                    metrics::uptime_ticks(),
                    "dicomscp",
                    "c-store",
                    "dataset-persisted",
                    logging::LogOutcome::Success,
                    "rsp-success",
                );
                // SOP Instance UID only — data-set bytes never enter the
                // audit chain (PHI).
                audit_dicom_event(
                    AuditAction::DataWrite,
                    "dicom_dataset",
                    AuditResult::Success,
                    Some(&cmd.affected_sop_instance_uid),
                );
                // Message channel (2026-12-06): tell an attached reader
                // WHERE the object is — never the data set.  The script
                // reads the file through the normal file API and FS ACL.
                if med_chan_svc::wants(med_chan_svc::Kind::Dicom) {
                    let uid = if cmd.affected_sop_instance_uid.is_empty() {
                        "unknown"
                    } else {
                        cmd.affected_sop_instance_uid.as_str()
                    };
                    let path = store_path(uid);
                    let mut peer = [0u8; med_chan::PEER_LEN];
                    if s.conns[ci].tls.client_identity_len >= med_chan::PEER_LEN {
                        peer.copy_from_slice(
                            &s.conns[ci].tls.client_identity[..med_chan::PEER_LEN],
                        );
                    }
                    let _ = med_chan_svc::offer(
                        med_chan_svc::Kind::Dicom,
                        med_chan::Msg {
                            // Receive-only: the handle is informational
                            // (there is no send path it could address).
                            conn: med_chan::ConnId {
                                slot: ci as u8,
                                gen: 0,
                            },
                            peer,
                            data: med_chan::dicom_notice(
                                &path,
                                &cmd.affected_sop_class_uid,
                                uid,
                                total,
                            ),
                        },
                    );
                }
                dicom::STATUS_SUCCESS
            }
            Err(StoreError::NoRoom) => {
                s.stores_failed += 1;
                logging::log_security(
                    metrics::uptime_ticks(),
                    "dicomscp",
                    "c-store-denied",
                    "no-room-for-dataset",
                    logging::LogOutcome::Denied,
                    "rsp-0xA700",
                );
                audit_dicom_event(
                    AuditAction::DataWrite,
                    "dicom_dataset",
                    AuditResult::Denied,
                    Some(&cmd.affected_sop_instance_uid),
                );
                dicom::STATUS_REFUSED_OUT_OF_RESOURCES
            }
            Err(StoreError::Duplicate) => {
                s.stores_failed += 1;
                logging::log_network(
                    metrics::uptime_ticks(),
                    "dicomscp",
                    "c-store-refused",
                    "duplicate-sop-instance",
                    logging::LogOutcome::Failure,
                    "rsp-0x0111",
                );
                audit_dicom_event(
                    AuditAction::DataWrite,
                    "dicom_dataset",
                    AuditResult::Denied,
                    Some(&cmd.affected_sop_instance_uid),
                );
                dicom::STATUS_DUPLICATE_SOP_INSTANCE
            }
            Err(StoreError::Fs) => {
                s.stores_failed += 1;
                logging::log_network(
                    metrics::uptime_ticks(),
                    "dicomscp",
                    "c-store-failed",
                    "fs-write",
                    logging::LogOutcome::Failure,
                    "rsp-0xA900",
                );
                audit_dicom_event(
                    AuditAction::DataWrite,
                    "dicom_dataset",
                    AuditResult::Failure,
                    Some(&cmd.affected_sop_instance_uid),
                );
                dicom::STATUS_ERROR_DATASET_MISMATCH
            }
        }
    };

    if s.conns[ci].spooled > 0 {
        // Gone already when the object was stored (renamed).
        let _ = fs::delete_path(&spool);
        s.conns[ci].spooled = 0;
        s.conns[ci].spool_cmp = None;
    }
    // Release the buffer before building the response.
    s.conns[ci].data_buf = Vec::new();
    s.conns[ci].data_overflow = false;
    s.conns[ci].store_hdr_len = 0;

    let rsp = dicom::build_cstore_rsp(
        cmd.message_id,
        &cmd.affected_sop_class_uid,
        &cmd.affected_sop_instance_uid,
        status,
    );
    if send_dimse(s, ci, ctx, &rsp).is_err() {
        return oom_close(s, ci, "cstore-rsp");
    }
    true
}

// ── Storage ─────────────────────────────────────────────────────────────────

/// Path a SOP Instance UID is stored under: `/rec/dicom/<uid>.dcm`, or the
/// hashed `u-<24 hex>.dcm` form when that name would not fit an EFS2 path
/// component (dicom_file::store_file_name).  The hash is of the UID text —
/// an identifier, never data-set bytes.
fn store_path(uid: &str) -> String {
    let (name, len) = dicom_file::store_file_name(uid, &sha256(uid.as_bytes()));
    // The name is ASCII by construction ([0-9.] or hex).
    let name = core::str::from_utf8(&name[..len]).unwrap_or("unknown.dcm");
    alloc::format!("{}/{}", DICOM_STORE_DIR, name)
}

/// Persist one received object as a Part 10 file under DICOM_STORE_DIR.
///
/// `file` is the Part 10 header (`hdr_len` bytes, built when the
/// C-STORE-RQ arrived) followed by the data set exactly as reassembled from
/// the data PDVs.  A stored object is NEVER overwritten
/// (source-image integrity, 2026-12-10; it used to be last-write-wins): the
/// same bytes again are a success with no write (an SCU retry), different
/// bytes under the same UID are refused as a duplicate SOP instance and the
/// original stays.  A file from before 2026-12-12 is a RAW data set with no
/// header: when it holds the same data set the retry is a success and the
/// file is left exactly as it is (not converted — rewriting an original is
/// the one thing this function never does); a different one is a duplicate.
/// The UID arrived through dicom::parse_uid ([0-9.]
/// charset, ≤ 64 B) so the path cannot escape the directory; `/rec` and
/// `/rec/dicom` are created lazily (AlreadyExists is success).  Data-set
/// contents are PHI and are never logged — the write result is reported as
/// a bare status.
fn store_dataset(cmd: &dicom::DimseCommand, file: &[u8], hdr_len: usize) -> Result<(), StoreError> {
    let uid = if cmd.affected_sop_instance_uid.is_empty() {
        // Defensive: the RQ validator rejects empty UIDs before arming.
        "unknown"
    } else {
        cmd.affected_sop_instance_uid.as_str()
    };
    let path = store_path(uid);
    let _ = fs::create_dir_path("/rec");
    let _ = fs::create_dir_path(DICOM_STORE_DIR);
    let dataset = file.get(hdr_len..).unwrap_or(&[]);
    // What the stored bytes are compared with: the whole file, or — for a
    // pre-Part-10 raw file — the data set alone.
    let (expect, size) = match fs::stat_path(&path) {
        Err(_) => return write_new(&path, file),
        Ok((_, size)) if size as usize == file.len() => (file, size as usize),
        Ok((_, size)) if size as usize == dataset.len() => (dataset, size as usize),
        Ok(_) => return Err(StoreError::Duplicate),
    };
    // Same length: compare the bytes.  A file that cannot be read back is
    // treated as different - unknown means keep it.
    let mut old: Vec<u8> = Vec::new();
    if old.try_reserve_exact(size).is_err() {
        return Err(StoreError::Duplicate);
    }
    old.resize(size, 0);
    match fs::read_file_path(&path, &mut old) {
        Ok(n) if n == old.len() => {}
        _ => return Err(StoreError::Duplicate),
    }
    match dicom::store_decision(Some(&old), expect) {
        dicom::StoreDecision::Write => write_new(&path, file),
        dicom::StoreDecision::AlreadyStored => Ok(()),
        dicom::StoreDecision::Duplicate => Err(StoreError::Duplicate),
    }
}

/// Is storage off, so that a received object would not be kept?
fn inbound_store_off() -> bool {
    matches!(
        super::persistence_policy::decide(
            super::persistence_policy::PersistOp::InboundStore,
            fs::persist_state(),
        ),
        super::persistence_policy::Decision::Refuse(_)
    )
}

/// Where a large object is collected.  Not `*.dcm`, so no query sees it.
fn spool_path(ci: usize) -> String {
    alloc::format!("{}/.in-{}.part", DICOM_STORE_DIR, ci)
}

/// Move the buffered part of an object to its spool file: whole extents,
/// or everything when `last`.  On failure the object is given up
/// (`data_overflow`, answered 0xA700 on its last fragment).  Only from a
/// pump origin where file-system access is legal.
fn spool_out(c: &mut DicomScpConn, ci: usize, last: bool) {
    let n = if last {
        c.data_buf.len()
    } else {
        c.data_buf.len() / SPOOL_ALIGN * SPOOL_ALIGN
    };
    if n == 0 {
        return;
    }
    let path = spool_path(ci);
    let ok = !inbound_store_off()
        && has_room(n, c.spooled == 0)
        && if c.spooled == 0 {
            let _ = fs::create_dir_path("/rec");
            let _ = fs::create_dir_path(DICOM_STORE_DIR);
            c.spool_stale = true;
            fs::upsert_file_path(&path, &c.data_buf[..n]).is_ok()
        } else {
            fs::append_file_path(&path, &c.data_buf[..n]).is_ok()
        };
    if ok {
        c.data_buf.drain(..n);
        c.spooled += n as u64;
        return;
    }
    let _ = fs::delete_path(&path);
    c.spooled = 0;
    c.data_overflow = true;
    c.data_buf = Vec::new();
    logging::log_security(
        metrics::uptime_ticks(),
        "dicomscp",
        "c-store-denied",
        "no-room-for-dataset",
        logging::LogOutcome::Denied,
        "rsp-pending-0xA700",
    );
}

/// `store_dataset` for an object in its spool file: the same rules, but a
/// stored object of the same UID is compared one chunk per call (`None` =
/// call again), because reading gigabytes in one poll would stop the device.
fn settle_spool(
    c: &mut DicomScpConn,
    cmd: &dicom::DimseCommand,
    spool: &str,
    total: u64,
) -> Option<Result<(), StoreError>> {
    let path = store_path(&cmd.affected_sop_instance_uid);
    let Ok((_, size)) = fs::stat_path(&path) else {
        return Some(fs::rename_path(spool, &path).map_err(|_| StoreError::Fs));
    };
    let (pos, off) = match c.spool_cmp {
        Some(at) => at,
        None if size == total => (0, 0),
        // A raw file from before 2026-12-12: compare the data set alone.
        None if size == total - c.store_hdr_len as u64 => (0, c.store_hdr_len as u64),
        None => return Some(Err(StoreError::Duplicate)),
    };
    let n = (size - pos).min(SPOOL_CHUNK as u64) as usize;
    if n == 0 {
        return Some(Ok(()));
    }
    let mut bufs: [Vec<u8>; 2] = [Vec::new(), Vec::new()];
    for (buf, (file, at)) in bufs
        .iter_mut()
        .zip([(path.as_str(), pos), (spool, off + pos)])
    {
        // Not readable = different: unknown means keep the stored one.
        if buf.try_reserve_exact(n).is_err() {
            return Some(Err(StoreError::Duplicate));
        }
        buf.resize(n, 0);
        if fs::read_file_chunk_path(file, at as usize, buf) != Ok(n) {
            return Some(Err(StoreError::Duplicate));
        }
    }
    if bufs[0] != bufs[1] {
        return Some(Err(StoreError::Duplicate));
    }
    c.spool_cmp = Some((pos + n as u64, off));
    None
}

/// `dicom_file::store_has_room` on the volume as it is now.  Asked for every
/// object, small or spooled: the reserved share is worth nothing if many
/// small objects can fill it.
fn has_room(n: usize, new_file: bool) -> bool {
    dicom_file::store_has_room(n, new_file, fs::capacity_summary())
}

fn write_new(path: &str, file: &[u8]) -> Result<(), StoreError> {
    if !has_room(file.len(), true) {
        return Err(StoreError::NoRoom);
    }
    fs::upsert_file_path(path, file)
        .map(|_| ())
        .map_err(|_| StoreError::Fs)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StoreError {
    Fs,
    /// Only the reserved share of the volume is left.
    NoRoom,
    /// Different bytes under a stored SOP Instance UID: refused.
    Duplicate,
}

// ── C-FIND (Study Root Query/Retrieve - FIND, 2026-12-12) ──────────────────
//
// The query runs over the Part 10 files in DICOM_STORE_DIR — there is no
// index to keep in step with the store, so an object is findable exactly
// when its file is there (an operator `rm` or `format fs` needs no second
// step).  Parsing, matching and response encoding are the pure leaf
// dicom_file.rs; this is only the pacing and the I/O.
//
// Identifier bytes, attribute values and matches are PHI: the log and the
// audit chain get the verdict and counts only.

/// Validate a C-FIND-RQ and arm the identifier reassembly.
unsafe fn handle_cfind_rq(
    s: &mut DicomScpServerState,
    ci: usize,
    ctx: u8,
    cmd: dicom::DimseCommand,
    kind: u8,
) -> bool {
    let sop = if kind == SOP_KIND_WORKLIST_FIND {
        dicom::SOP_MODALITY_WORKLIST_FIND
    } else {
        dicom::SOP_STUDY_ROOT_FIND
    };
    if cmd.affected_sop_class_uid != sop || cmd.command_data_set_type == 0x0101 {
        // Wrong SOP class for this context, or no identifier at all (the
        // Query/Retrieve Level is required): "identifier does not match
        // SOP class".
        return refuse_find_sop(
            s,
            ci,
            ctx,
            cmd.message_id,
            sop,
            dicom_file::STATUS_IDENTIFIER_MISMATCH,
            "query-level-missing",
        );
    }
    if let Err(reason) = read_grant(
        s,
        ci,
        (kind == SOP_KIND_WORKLIST_FIND).then_some(WORKLIST_AUDIT),
    ) {
        return refuse_find_sop(
            s,
            ci,
            ctx,
            cmd.message_id,
            sop,
            dicom_file::STATUS_NOT_AUTHORIZED,
            reason,
        );
    }
    s.conns[ci].pending_find = Some(cmd);
    s.conns[ci].pending_find_ctx = ctx;
    s.conns[ci].find_buf = Vec::new();
    s.conns[ci].find_overflow = false;
    true
}

/// May this client read from the device?
///
/// A query reads back patient and study attributes of objects that any
/// client stored, so it needs its own grant on the verified certificate
/// (`session::SCOPE_DICOM_QUERY`; the zero-trust bundle or the signed scope
/// table).  Storing needs none.  Security review 2026-12-12.
///
/// `patient_data` = the audit resource of a read that goes further: the
/// worklist (HL7 orders from ANOTHER system) and C-GET (whole images).
/// `DICOM_QUERY` was granted for looking up stored objects, so it must not
/// widen by itself: the certificate also needs the patient-data read scope
/// (the one the FHIR patient routes ask for), and the operator switch for
/// their data must be on (worklist: `medstream enable fhir`, C-GET:
/// `medstream enable dicom-get`, off by default; owner
/// decision 2026-12-13 - the existing switch).  A refusal of those writes a
/// Denied row.  Security review 2026-12-13.
///
/// `Err` is the static reason for 0124H, Refused: Not authorized.
unsafe fn read_grant(
    s: &DicomScpServerState,
    ci: usize,
    patient_data: Option<&'static str>,
) -> Result<(), &'static str> {
    let t = &s.conns[ci].tls;
    let has = |scope: u64| {
        t.client_cert_verified
            && t.client_identity_len >= 32
            && session::identity_has_required_scope(&t.client_identity[..32], scope)
    };
    if !has(session::SCOPE_DICOM_QUERY) {
        return Err("not-authorized");
    }
    let Some(audit) = patient_data else {
        return Ok(());
    };
    let reason = if !has(SCOPE_PATIENT_READ) {
        "not-authorized"
    } else if audit == RETRIEVE_AUDIT && !med_chan_svc::dicom_get_enabled() {
        "retrieval-switched-off"
    } else if audit != RETRIEVE_AUDIT && !med_chan_svc::fhir_read_enabled() {
        "remote-reads-switched-off"
    } else {
        return Ok(());
    };
    crate::kernel::audit::audit_log(0, AuditAction::MedStream, audit, AuditResult::Denied, 0);
    Err(reason)
}

/// Accumulate one identifier fragment; on the last one parse the query and
/// start matching.
unsafe fn handle_find_identifier_pdv(
    s: &mut DicomScpServerState,
    ci: usize,
    data: &[u8],
    is_last: bool,
) -> bool {
    if !s.conns[ci].find_overflow {
        if s.conns[ci].find_buf.len() + data.len() > identifier_cap(&s.conns[ci])
            || s.conns[ci].find_buf.try_reserve(data.len()).is_err()
        {
            s.conns[ci].find_overflow = true;
            s.conns[ci].find_buf = Vec::new();
        } else {
            s.conns[ci].find_buf.extend_from_slice(data);
        }
    }
    if !is_last {
        return true;
    }
    let Some(cmd) = s.conns[ci].pending_find.take() else {
        abort_conn(s, ci, dicom::ABORT_REASON_UNEXPECTED_PDU);
        return true;
    };
    let ctx = s.conns[ci].pending_find_ctx;
    let identifier = core::mem::take(&mut s.conns[ci].find_buf);
    if matches!(
        cmd.command_field,
        dicom::CMD_N_CREATE_RQ | dicom::CMD_N_SET_RQ
    ) {
        let overflow = core::mem::take(&mut s.conns[ci].find_overflow);
        return take_exam_report(s, ci, ctx, &cmd, &identifier, overflow);
    }
    if cmd.command_field == dicom::CMD_C_GET_RQ {
        let overflow = core::mem::take(&mut s.conns[ci].find_overflow);
        return start_get(s, ci, ctx, cmd.message_id, &identifier, overflow);
    }
    let worklist = cmd.affected_sop_class_uid == dicom::SOP_MODALITY_WORKLIST_FIND;
    if s.conns[ci].find_overflow {
        s.conns[ci].find_overflow = false;
        return refuse_find_sop(
            s,
            ci,
            ctx,
            cmd.message_id,
            if worklist {
                dicom::SOP_MODALITY_WORKLIST_FIND
            } else {
                dicom::SOP_STUDY_ROOT_FIND
            },
            dicom_file::STATUS_UNABLE_TO_PROCESS,
            "identifier-too-long",
        );
    }
    if worklist {
        // Asked again (2026-12-23): the peer decides when the identifier
        // comes, and the switch may have gone off since the command.
        if let Err(reason) = read_grant(s, ci, Some(WORKLIST_AUDIT)) {
            return refuse_find_sop(
                s,
                ci,
                ctx,
                cmd.message_id,
                dicom::SOP_MODALITY_WORKLIST_FIND,
                dicom_file::STATUS_NOT_AUTHORIZED,
                reason,
            );
        }
        return answer_worklist(s, ci, ctx, cmd.message_id, &identifier);
    }
    let query = match dicom_file::parse_query(&identifier) {
        Ok(q) => q,
        Err(r) => return refuse_find(s, ci, ctx, cmd.message_id, r.status(), r.reason()),
    };

    let mut prefix: Vec<u8> = Vec::new();
    if prefix
        .try_reserve_exact(dicom_file::META_PREFIX_LEN)
        .is_err()
    {
        return refuse_find(
            s,
            ci,
            ctx,
            cmd.message_id,
            dicom_file::STATUS_OUT_OF_RESOURCES,
            "out-of-resources",
        );
    }
    prefix.resize(dicom_file::META_PREFIX_LEN, 0);
    s.conns[ci].find_job = Some(FindJob {
        message_id: cmd.message_id,
        ctx,
        collector: dicom_file::Collector::new(query),
        names: Vec::new(),
        listed: false,
        next: 0,
        skipped: 0,
        prefix,
        cancelled: false,
        audited: false,
    });
    true
}

/// Answer a worklist C-FIND from the kept HL7 orders.  No file access, so
/// it runs where the identifier arrives.  Counts only reach the log and
/// the audit chain; what matched is patient data.
#[cfg(feature = "mllp")]
unsafe fn answer_worklist(
    s: &mut DicomScpServerState,
    ci: usize,
    ctx: u8,
    message_id: u16,
    identifier: &[u8],
) -> bool {
    use crate::kernel::dicom_mwl;
    let sop = dicom::SOP_MODALITY_WORKLIST_FIND;
    let query = match dicom_mwl::parse_query(identifier) {
        Ok(q) => q,
        Err(r) => return refuse_find_sop(s, ci, ctx, message_id, sop, r.status(), r.reason()),
    };
    // `None`: the MLLP listener holds the store this instant.  Not an
    // empty worklist - "nothing scheduled" would be a wrong answer.
    let hide_done = med_chan_svc::hide_done_exams();
    let Some(results) =
        crate::kernel::mllpd::with_records(|store| dicom_mwl::answer(&query, store, hide_done))
    else {
        return refuse_find_sop(
            s,
            ci,
            ctx,
            message_id,
            sop,
            dicom_file::STATUS_OUT_OF_RESOURCES,
            "records-in-use-try-again",
        );
    };
    if !queue_find_responses(s, ci, ctx, message_id, sop, &results, true) {
        return oom_close(s, ci, "cfind-rsp");
    }
    s.finds_answered += 1;
    logging::log_network(
        metrics::uptime_ticks(),
        "dicomscp",
        "c-find-worklist",
        if results.is_empty() {
            "no-match"
        } else {
            "matches-returned"
        },
        logging::LogOutcome::Success,
        "rsp-success",
    );
    crate::kernel::audit::audit_log(
        0,
        AuditAction::MedStream,
        WORKLIST_AUDIT,
        AuditResult::Success,
        u32::try_from(results.len()).unwrap_or(u32::MAX),
    );
    true
}

/// A build without the MLLP listener never accepts the worklist context.
#[cfg(not(feature = "mllp"))]
unsafe fn answer_worklist(
    s: &mut DicomScpServerState,
    ci: usize,
    ctx: u8,
    message_id: u16,
    _identifier: &[u8],
) -> bool {
    refuse_find_sop(
        s,
        ci,
        ctx,
        message_id,
        dicom::SOP_MODALITY_WORKLIST_FIND,
        dicom_file::STATUS_UNABLE_TO_PROCESS,
        "no-order-source",
    )
}

// ── Exam reports (Modality Performed Procedure Step, 2026-12-23) ───────────
//
// Reading, rules and the match to an order are the pure leaf dicom_mpps.rs;
// the exams are kept in the HL7 store.  Whether an order was found is not
// told to the client.

/// Audit resource of an exam report.
const EXAM_AUDIT: &str = "dicom_exam";

/// Longest data set of the request that waits for one.
fn identifier_cap(c: &DicomScpConn) -> usize {
    #[cfg(feature = "mllp")]
    if c.pending_find.as_ref().is_some_and(|q| {
        matches!(
            q.command_field,
            dicom::CMD_N_CREATE_RQ | dicom::CMD_N_SET_RQ
        )
    }) {
        return crate::kernel::dicom_mpps::MAX_DATA_SET;
    }
    let _ = c;
    dicom_file::MAX_IDENTIFIER_LEN
}

/// Validate an N-CREATE-RQ / N-SET-RQ and arm the data-set reassembly.  As
/// for C-STORE the verified client certificate is the grant: a report gives
/// nothing back and changes no order.
unsafe fn handle_exam_rq(
    s: &mut DicomScpServerState,
    ci: usize,
    ctx: u8,
    cmd: dicom::DimseCommand,
) -> bool {
    let t = &s.conns[ci].tls;
    let refused = if !t.client_cert_verified || t.client_identity_len < 32 {
        Some((dicom_file::STATUS_NOT_AUTHORIZED, "not-authorized"))
    } else if cmd.affected_sop_class_uid != dicom::SOP_MPPS {
        Some((0x0118, "sop-class-mismatch"))
    } else if cmd.affected_sop_instance_uid.is_empty() {
        Some((0x0117, "instance-uid-missing"))
    } else if cmd.command_data_set_type == 0x0101 {
        Some((0x0120, "data-set-missing"))
    } else {
        None
    };
    if let Some((status, reason)) = refused {
        return answer_exam(s, ci, ctx, &cmd, status, None, reason);
    }
    s.conns[ci].pending_find = Some(cmd);
    s.conns[ci].pending_find_ctx = ctx;
    s.conns[ci].find_buf = Vec::new();
    s.conns[ci].find_overflow = false;
    true
}

/// The data set of an exam report is complete: keep what it says.
#[cfg(feature = "mllp")]
unsafe fn take_exam_report(
    s: &mut DicomScpServerState,
    ci: usize,
    ctx: u8,
    cmd: &dicom::DimseCommand,
    data: &[u8],
    overflow: bool,
) -> bool {
    use crate::kernel::{dicom_mpps, mllpd, wallclock};
    let mut owner = [0u8; 32];
    owner.copy_from_slice(&s.conns[ci].tls.client_identity[..32]);
    let uid = &cmd.affected_sop_instance_uid;
    let done = if overflow {
        Some(Err(dicom_mpps::Refusal::TooLarge))
    } else {
        mllpd::with_records_mut(|store| {
            let now = wallclock::monotonic_ms();
            if cmd.command_field == dicom::CMD_N_CREATE_RQ {
                dicom_mpps::create(store, uid, &owner, data, now)
            } else {
                dicom_mpps::set(store, uid, &owner, data, now)
            }
        })
    };
    let (status, id, reason) = match done {
        Some(Ok(())) => (dicom::STATUS_SUCCESS, None, ""),
        Some(Err(r)) => (r.status(), r.error_id(), r.reason()),
        None => (0x0213, None, "records-in-use-try-again"),
    };
    answer_exam(s, ci, ctx, cmd, status, id, reason)
}

/// A build without the MLLP listener never accepts the context.
#[cfg(not(feature = "mllp"))]
unsafe fn take_exam_report(
    s: &mut DicomScpServerState,
    ci: usize,
    ctx: u8,
    cmd: &dicom::DimseCommand,
    _data: &[u8],
    _overflow: bool,
) -> bool {
    answer_exam(s, ci, ctx, cmd, 0x0118, None, "no-order-source")
}

/// Audit an exam report with its verdict and answer it.
unsafe fn answer_exam(
    s: &mut DicomScpServerState,
    ci: usize,
    ctx: u8,
    cmd: &dicom::DimseCommand,
    status: u16,
    error_id: Option<u16>,
    reason: &'static str,
) -> bool {
    let ok = status == dicom::STATUS_SUCCESS;
    logging::log_network(
        metrics::uptime_ticks(),
        "dicomscp",
        if cmd.command_field == dicom::CMD_N_CREATE_RQ {
            "n-create"
        } else {
            "n-set"
        },
        if ok { "exam-report-taken" } else { reason },
        if ok {
            logging::LogOutcome::Success
        } else {
            logging::LogOutcome::Denied
        },
        if ok { "rsp-success" } else { "rsp-failure" },
    );
    audit_dicom_event(
        AuditAction::DataWrite,
        EXAM_AUDIT,
        if ok {
            AuditResult::Success
        } else {
            AuditResult::Denied
        },
        Some(&cmd.affected_sop_instance_uid),
    );
    let rsp = dicom::build_n_rsp(
        cmd.command_field,
        cmd.message_id,
        dicom::SOP_MPPS,
        &cmd.affected_sop_instance_uid,
        status,
        error_id,
        reason,
    );
    queue_message(s, ci, ctx, &rsp, None) || oom_close(s, ci, "exam-rsp")
}

/// Queue one Pending response per identifier and, with `done`, the final
/// Success.
/// `false` = heap pressure (or responses still queued); nothing was sent.
unsafe fn queue_find_responses(
    s: &mut DicomScpServerState,
    ci: usize,
    ctx: u8,
    message_id: u16,
    sop: &str,
    results: &[Vec<u8>],
    done: bool,
) -> bool {
    let (peer_max, own_cap) = pdu_limits(s, ci);
    let mut stream: Vec<u8> = Vec::new();
    let mut ok = true;
    let add = |stream: &mut Vec<u8>, is_command: bool, bytes: &[u8]| -> bool {
        match dicom::build_pdata_stream(ctx, is_command, bytes, peer_max, own_cap) {
            Ok(pdus) if stream.try_reserve(pdus.len()).is_ok() => {
                stream.extend_from_slice(&pdus);
                true
            }
            _ => false,
        }
    };
    let pending = dicom::build_cfind_rsp(message_id, sop, dicom_file::STATUS_PENDING, true, "");
    for identifier in results {
        ok = ok && add(&mut stream, true, &pending) && add(&mut stream, false, identifier);
    }
    if done {
        let last = dicom::build_cfind_rsp(message_id, sop, dicom::STATUS_SUCCESS, false, "");
        ok = ok && add(&mut stream, true, &last);
    }
    ok && s.conns[ci].out.load(stream)
}

/// Names of the stored objects (`*.dcm` files in DICOM_STORE_DIR), or the
/// static reason the query is refused with Out of Resources.
fn list_store() -> Result<Vec<([u8; fs::MAX_NAME_LEN], u8)>, &'static str> {
    let mut names: Vec<([u8; fs::MAX_NAME_LEN], u8)> = Vec::new();
    let Ok(Some(dir)) = fs::resolve_path(DICOM_STORE_DIR) else {
        return Ok(names);
    };
    let mut entries: Vec<fs::DirListEntry> = Vec::new();
    if entries.try_reserve_exact(MAX_FIND_SCAN + 1).is_err() {
        return Err("out-of-resources");
    }
    entries.resize(MAX_FIND_SCAN + 1, fs::DirListEntry::empty());
    let n = fs::list_dir(dir, &mut entries).unwrap_or(0);
    for e in &entries[..n.min(entries.len())] {
        let len = (e.name_len as usize).min(fs::MAX_NAME_LEN);
        if e.node_type != fs::NodeType::File || !e.name[..len].ends_with(b".dcm") {
            continue;
        }
        if names.len() >= MAX_FIND_SCAN {
            return Err("store-too-large-to-search");
        }
        if names.try_reserve(1).is_err() {
            return Err("out-of-resources");
        }
        names.push((e.name, len as u8));
    }
    Ok(names)
}

/// The stored objects for device Python (`dicom.stored()` / `dicom.find()`,
/// `med_py` op DICOM_KEPT): every `*.dcm` name in the store with its file
/// meta and query attributes when this reader can walk the object (same
/// rule as C-FIND: Part 10, Implicit VR Little Endian), `None` otherwise.
/// Returns how many objects were emitted, or the static refusal reason.
/// The CALLER has taken the kept-record gate
/// (`med_chan_svc::kept_read_allowed`) and runs where EFS2 access is legal
/// (the Python VM).  Security review 2026-12-12.
pub fn scan_store_for_script(
    mut emit: impl FnMut(&str, Option<(&dicom_file::FileMeta, &dicom_file::ObjectKeys)>),
) -> Result<usize, &'static str> {
    let names = list_store()?;
    let mut prefix: Vec<u8> = Vec::new();
    if prefix
        .try_reserve_exact(dicom_file::META_PREFIX_LEN)
        .is_err()
    {
        return Err("out-of-resources");
    }
    prefix.resize(dicom_file::META_PREFIX_LEN, 0);
    let mut rows = 0usize;
    for (name, len) in &names {
        let Ok(name) = core::str::from_utf8(&name[..*len as usize]) else {
            continue;
        };
        let path = alloc::format!("{}/{}", DICOM_STORE_DIR, name);
        let Ok((_, size)) = fs::stat_path(&path) else {
            continue;
        };
        let want = (size as usize).min(prefix.len());
        let got = fs::read_file_chunk_path(&path, 0, &mut prefix[..want]).unwrap_or(0);
        let head = &prefix[..got.min(want)];
        let read = dicom_file::parse_file_meta(head, size).ok().and_then(|m| {
            // A syntax the file leaf does not walk: listed, no keys.
            let enc = dicom_file::encoding_of(&m.transfer_syntax)?;
            let off = m.dataset_off as u64;
            dicom_file::scan_keys_enc(
                StoredFile {
                    path: &path,
                    len: size,
                    prefix: head,
                },
                off,
                enc,
            )
            .ok()
            .map(|k| (m, k))
        });
        emit(&path, read.as_ref().map(|(m, k)| (m, k)));
        rows += 1;
    }
    // The scratch held another object's attributes.
    prefix.fill(0);
    Ok(rows)
}

/// A stored file as a dicom_file::Source: the first bytes come from the
/// prefix already read, anything past it from the file.
struct StoredFile<'a> {
    path: &'a str,
    len: u64,
    prefix: &'a [u8],
}

impl dicom_file::Source for StoredFile<'_> {
    fn total_len(&self) -> u64 {
        self.len
    }
    fn read_at(&mut self, off: u64, out: &mut [u8]) -> usize {
        let Ok(start) = usize::try_from(off) else {
            return 0;
        };
        if let Some(src) = start
            .checked_add(out.len())
            .and_then(|end| self.prefix.get(start..end))
        {
            out.copy_from_slice(src);
            return out.len();
        }
        fs::read_file_chunk_path(self.path, start, out).unwrap_or(0)
    }
}

/// Advance a running C-FIND by FIND_FILES_PER_POLL stored objects; queue
/// the responses when the store is exhausted.  Returns false only when the
/// connection was hard-closed.
unsafe fn step_find(s: &mut DicomScpServerState, ci: usize) -> bool {
    // The matches already queued go out first: their number in RAM stays
    // bounded, and nothing below may write into the middle of them.
    if !s.conns[ci].out.is_idle() {
        return true;
    }
    if s.conns[ci].find_job.as_ref().is_some_and(|j| j.cancelled) {
        return finish_cancelled_find(s, ci);
    }
    // Every step below reads EFS2; see FILE SYSTEM ACCESS in the header.
    if !crate::kernel::svc::listener_fs_legal() {
        return true;
    }
    // Asked again before every group of matches, as for C-GET: a grant
    // withdrawn meanwhile ends the search (2026-12-23).
    if let Err(reason) = read_grant(s, ci, None) {
        let Some(job) = s.conns[ci].find_job.take() else {
            return true;
        };
        return refuse_find(
            s,
            ci,
            job.ctx,
            job.message_id,
            dicom_file::STATUS_NOT_AUTHORIZED,
            reason,
        );
    }
    if s.conns[ci].find_job.as_ref().is_some_and(|j| !j.listed) {
        // The store's file names, once.  No directory yet = nothing stored.
        match list_store() {
            Ok(names) => {
                if let Some(job) = s.conns[ci].find_job.as_mut() {
                    job.names = names;
                    job.listed = true;
                }
            }
            Err(reason) => {
                let Some(job) = s.conns[ci].find_job.take() else {
                    return true;
                };
                return refuse_find(
                    s,
                    ci,
                    job.ctx,
                    job.message_id,
                    dicom_file::STATUS_OUT_OF_RESOURCES,
                    reason,
                );
            }
        }
    }
    let called_ae = s.conns[ci].called_ae;
    let retrieve_ae = dicom::ae_title_str(&called_ae).as_bytes();
    let Some(job) = s.conns[ci].find_job.as_mut() else {
        return true;
    };
    for _ in 0..FIND_FILES_PER_POLL {
        if job.next >= job.names.len() || job.collector.overflowed() {
            break;
        }
        let (name, len) = job.names[job.next];
        job.next += 1;
        let Ok(name) = core::str::from_utf8(&name[..len as usize]) else {
            job.skipped += 1;
            continue;
        };
        let path = alloc::format!("{}/{}", DICOM_STORE_DIR, name);
        // A file that vanished, a raw pre-Part-10 data set, another
        // transfer syntax or a damaged data set is not a query error: the
        // object is just not findable.
        let Ok((_, size)) = fs::stat_path(&path) else {
            job.skipped += 1;
            continue;
        };
        let want = (size as usize).min(job.prefix.len());
        let got = fs::read_file_chunk_path(&path, 0, &mut job.prefix[..want]).unwrap_or(0);
        let prefix = &job.prefix[..got.min(want)];
        let keys = dicom_file::parse_file_meta(prefix, size)
            .ok()
            .and_then(|m| {
                let enc = dicom_file::encoding_of(&m.transfer_syntax)?;
                dicom_file::scan_keys_enc(
                    StoredFile {
                        path: &path,
                        len: size,
                        prefix,
                    },
                    m.dataset_off as u64,
                    enc,
                )
                .ok()
            });
        match keys {
            Some(k) => job.collector.offer(&k, retrieve_ae),
            None => job.skipped += 1,
        }
    }
    // The scratch held another object's attributes.
    job.prefix.fill(0);
    if job.next < job.names.len() && !job.collector.overflowed() {
        if job.collector.results().len() < FIND_BATCH {
            return true;
        }
        let batch = job.collector.take_results();
        audit_find_once(job);
        let (ctx, id) = (job.ctx, job.message_id);
        if !queue_find_responses(s, ci, ctx, id, dicom::SOP_STUDY_ROOT_FIND, &batch, false) {
            return oom_close(s, ci, "cfind-rsp");
        }
        return true;
    }
    finish_find(s, ci)
}

/// Queue the Pending responses and the final C-FIND-RSP of a finished query.
unsafe fn finish_find(s: &mut DicomScpServerState, ci: usize) -> bool {
    let Some(mut job) = s.conns[ci].find_job.take() else {
        return true;
    };
    if job.collector.overflowed() {
        // Heap pressure.  The failure status tells the SCU that matches it
        // may already hold are not the whole answer.
        return refuse_find(
            s,
            ci,
            job.ctx,
            job.message_id,
            dicom_file::STATUS_OUT_OF_RESOURCES,
            "out-of-resources",
        );
    }
    audit_find_once(&mut job);
    if !queue_find_responses(
        s,
        ci,
        job.ctx,
        job.message_id,
        dicom::SOP_STUDY_ROOT_FIND,
        job.collector.results(),
        true,
    ) {
        // Heap pressure (or, unreachable, responses still queued).
        return oom_close(s, ci, "cfind-rsp");
    }
    s.finds_answered += 1;
    // Counts only: how many matched is not PHI, what matched is.
    logging::log_network(
        metrics::uptime_ticks(),
        "dicomscp",
        "c-find",
        if job.collector.matched() == 0 {
            "no-match"
        } else {
            "matches-returned"
        },
        logging::LogOutcome::Success,
        if job.skipped == 0 {
            "rsp-success"
        } else {
            "rsp-success-some-objects-unreadable"
        },
    );
    true
}

/// The DataRead row of a query, before its first match is queued.  A query
/// that ends early later adds its own Failure row.
fn audit_find_once(job: &mut FindJob) {
    if !job.audited {
        job.audited = true;
        audit_dicom_event(
            AuditAction::DataRead,
            "dicom_query",
            AuditResult::Success,
            None,
        );
    }
}

/// Answer a C-FIND with one final failure / refusal response.
///
/// `reason` is a static, content-free label: it goes to the log and into
/// the response's Error Comment so an integrator sees WHY without the
/// identifier (PHI) being echoed anywhere.
unsafe fn refuse_find(
    s: &mut DicomScpServerState,
    ci: usize,
    ctx: u8,
    message_id: u16,
    status: u16,
    reason: &'static str,
) -> bool {
    refuse_find_sop(
        s,
        ci,
        ctx,
        message_id,
        dicom::SOP_STUDY_ROOT_FIND,
        status,
        reason,
    )
}

/// [`refuse_find`] for either find SOP class.
unsafe fn refuse_find_sop(
    s: &mut DicomScpServerState,
    ci: usize,
    ctx: u8,
    message_id: u16,
    sop: &str,
    status: u16,
    reason: &'static str,
) -> bool {
    let rsp = dicom::build_cfind_rsp(message_id, sop, status, false, reason);
    // Through `out`: matches of the same query may have filled the TLS
    // buffer just before.
    if !queue_message(s, ci, ctx, &rsp, None) {
        return oom_close(s, ci, "cfind-rsp");
    }
    s.finds_refused += 1;
    logging::log_network(
        metrics::uptime_ticks(),
        "dicomscp",
        "c-find-refused",
        reason,
        logging::LogOutcome::Denied,
        "rsp-failure",
    );
    audit_dicom_event(
        AuditAction::DataRead,
        "dicom_query",
        AuditResult::Denied,
        None,
    );
    true
}

/// C-CANCEL-RQ (PS3.7 §9.3.2.3): end a running C-FIND or C-GET with the
/// Cancel status, after what is already queued.  One that arrives when
/// nothing is running (it crossed the final response) has nothing to cancel
/// and no response of its own.
unsafe fn handle_ccancel(s: &mut DicomScpServerState, ci: usize) -> bool {
    if let Some(job) = s.conns[ci].find_job.as_mut() {
        job.cancelled = true;
    }
    if let Some(job) = s.conns[ci].get_job.as_mut() {
        job.cancelled = true;
    }
    true
}

unsafe fn finish_cancelled_find(s: &mut DicomScpServerState, ci: usize) -> bool {
    let Some(job) = s.conns[ci].find_job.take() else {
        return true;
    };
    let rsp = dicom::build_cfind_rsp(
        job.message_id,
        dicom::SOP_STUDY_ROOT_FIND,
        dicom_file::STATUS_CANCEL,
        false,
        "",
    );
    if !queue_message(s, ci, job.ctx, &rsp, None) {
        return oom_close(s, ci, "cfind-rsp");
    }
    logging::log_network(
        metrics::uptime_ticks(),
        "dicomscp",
        "c-find-cancelled",
        "c-cancel-rq",
        logging::LogOutcome::Info,
        "rsp-0xFE00",
    );
    audit_dicom_event(
        AuditAction::DataRead,
        "dicom_query",
        AuditResult::Failure,
        None,
    );
    true
}

// ── C-GET (Study Root Query/Retrieve - GET, 2026-12-23) ────────────────────
//
// The caller names objects by UID; each comes back as a C-STORE on the same
// association, in a context where the CALLER took the SCP role.  One object
// in flight, read from the file GET_READ_CHUNK at a time, so its size does
// not matter.  All messages go through `out`, in order.

/// Validate a C-GET-RQ and arm the identifier reassembly.
unsafe fn handle_cget_rq(
    s: &mut DicomScpServerState,
    ci: usize,
    ctx: u8,
    cmd: dicom::DimseCommand,
) -> bool {
    if cmd.affected_sop_class_uid != dicom::SOP_STUDY_ROOT_GET
        || cmd.command_data_set_type == 0x0101
    {
        return refuse_get(
            s,
            ci,
            ctx,
            cmd.message_id,
            dicom_file::STATUS_IDENTIFIER_MISMATCH,
            "query-level-missing",
        );
    }
    if let Err(reason) = read_grant(s, ci, Some(RETRIEVE_AUDIT)) {
        return refuse_get(
            s,
            ci,
            ctx,
            cmd.message_id,
            dicom_file::STATUS_NOT_AUTHORIZED,
            reason,
        );
    }
    s.conns[ci].pending_find = Some(cmd);
    s.conns[ci].pending_find_ctx = ctx;
    s.conns[ci].find_buf = Vec::new();
    s.conns[ci].find_overflow = false;
    true
}

/// The identifier is complete: parse it and start the search.
unsafe fn start_get(
    s: &mut DicomScpServerState,
    ci: usize,
    ctx: u8,
    message_id: u16,
    identifier: &[u8],
    overflow: bool,
) -> bool {
    let query = if overflow {
        Err(dicom_file::QueryRefusal::Malformed)
    } else {
        dicom_file::parse_retrieve(identifier)
    };
    let mut prefix: Vec<u8> = Vec::new();
    let query = query.and_then(|q| {
        prefix
            .try_reserve_exact(dicom_file::META_PREFIX_LEN)
            .map_err(|_| dicom_file::QueryRefusal::OutOfMemory)?;
        prefix.resize(dicom_file::META_PREFIX_LEN, 0);
        Ok(q)
    });
    let query = match query {
        Ok(q) => q,
        Err(r) => return refuse_get(s, ci, ctx, message_id, r.status(), r.reason()),
    };
    s.conns[ci].get_job = Some(GetJob {
        message_id,
        ctx,
        query,
        names: Vec::new(),
        listed: false,
        next: 0,
        prefix,
        found: Vec::new(),
        sent: 0,
        current: None,
        sub_id: 0,
        ops: dicom::SubOps::default(),
        failed: Vec::new(),
        cancelled: false,
    });
    true
}

/// Advance a running C-GET by one step.  Returns false only when the
/// connection was hard-closed.
unsafe fn step_get(s: &mut DicomScpServerState, ci: usize) -> bool {
    if !s.conns[ci].out.is_idle() {
        return true;
    }
    let Some(job) = s.conns[ci].get_job.as_mut() else {
        return true;
    };
    if job.current.is_none() && job.cancelled {
        return finish_get(s, ci, dicom_file::STATUS_CANCEL, "");
    }
    // Everything below reads EFS2; see FILE SYSTEM ACCESS in the header.
    // The object is out and only its C-STORE-RSP is missing: the idle timer
    // runs, so a peer that never answers is reaped.
    if job.current.as_ref().is_some_and(|c| c.off >= c.size) {
        return true;
    }
    s.conns[ci].idle_polls = 0;
    if !crate::kernel::svc::listener_fs_legal() {
        return true;
    }
    let mid_object = job.current.is_some();
    // Asked again before every part: a scope dropped from the certificate or
    // the operator switch turned off stops a running retrieval.
    if let Err(reason) = read_grant(s, ci, Some(RETRIEVE_AUDIT)) {
        if mid_object {
            // Half a data set cannot be taken back (see send_object_part).
            s.conns[ci].get_job = None;
            abort_conn(s, ci, dicom::ABORT_REASON_NOT_SPECIFIED);
            return true;
        }
        return finish_get(s, ci, dicom_file::STATUS_NOT_AUTHORIZED, reason);
    }
    if mid_object {
        return send_object_part(s, ci);
    }
    let Some(job) = s.conns[ci].get_job.as_mut() else {
        return true;
    };
    if !job.listed {
        match list_store() {
            Ok(names) => {
                job.names = names;
                job.listed = true;
            }
            Err(reason) => {
                return finish_get(s, ci, dicom_file::STATUS_OUT_OF_RESOURCES, reason);
            }
        }
    }
    if job.next < job.names.len() {
        for _ in 0..FIND_FILES_PER_POLL {
            let Some(name) = job.names.get(job.next) else {
                break;
            };
            job.next += 1;
            let Some(object) = match_object(name, &job.query, &mut job.prefix) else {
                continue;
            };
            if job.found.try_reserve(1).is_err() {
                return finish_get(
                    s,
                    ci,
                    dicom_file::STATUS_OUT_OF_RESOURCES,
                    "out-of-resources",
                );
            }
            job.found.push(object);
        }
        // The scratch held another object's attributes.
        job.prefix.fill(0);
        if job.next < job.names.len() {
            return true;
        }
        job.ops.remaining = u16::try_from(job.found.len()).unwrap_or(u16::MAX);
        // Written before the first byte leaves, so a peer that drops the
        // connection halfway cannot avoid it.
        crate::kernel::audit::audit_log(
            0,
            AuditAction::MedStream,
            RETRIEVE_AUDIT,
            AuditResult::Success,
            u32::from(job.ops.remaining),
        );
    }
    if job.sent >= job.found.len() {
        let status =
            dicom_file::retrieve_status(job.ops.completed, job.ops.failed, job.ops.warning);
        return finish_get(s, ci, status, "");
    }
    send_next_object(s, ci)
}

/// The stored object `name` when it matches a C-GET.  A file that cannot be
/// read as Part 10 is not retrievable, as it is not findable.
fn match_object(
    name: &([u8; fs::MAX_NAME_LEN], u8),
    query: &dicom_file::Query,
    prefix: &mut [u8],
) -> Option<FoundObject> {
    let path = object_path(name)?;
    let (_, size) = fs::stat_path(&path).ok()?;
    let want = (size as usize).min(prefix.len());
    let got = fs::read_file_chunk_path(&path, 0, &mut prefix[..want]).ok()?;
    let head = &prefix[..got.min(want)];
    let meta = dicom_file::parse_file_meta(head, size).ok()?;
    let dataset_off = meta.dataset_off as u64;
    let keys = dicom_file::scan_keys_enc(
        StoredFile {
            path: &path,
            len: size,
            prefix: head,
        },
        dataset_off,
        dicom_file::encoding_of(&meta.transfer_syntax)?,
    )
    .ok()?;
    if !dicom_file::query_matches(query, &keys) {
        return None;
    }
    let at = |table: &[&str], uid: &[u8]| table.iter().position(|t| t.as_bytes() == uid);
    Some(FoundObject {
        name: *name,
        class: at(&dicom::STORAGE_CLASSES, &meta.sop_class),
        syntax: at(&dicom::STORAGE_SYNTAXES, &meta.transfer_syntax),
        dataset_off,
        size,
        sop: meta.sop_instance,
        replaced: false,
    })
}

fn object_path(name: &([u8; fs::MAX_NAME_LEN], u8)) -> Option<String> {
    let text = core::str::from_utf8(name.0.get(..usize::from(name.1))?).ok()?;
    Some(alloc::format!("{}/{}", DICOM_STORE_DIR, text))
}

/// Queue the C-STORE-RQ of the next object, or count it as failed when the
/// peer accepted no context it can travel in.
unsafe fn send_next_object(s: &mut DicomScpServerState, ci: usize) -> bool {
    let c = &mut s.conns[ci];
    let Some(job) = c.get_job.as_mut() else {
        return true;
    };
    let Some(object) = job.found.get(job.sent) else {
        return true;
    };
    job.sent += 1;
    let context = c.accepted[..c.accepted_count].iter().find(|a| {
        !object.replaced
            && a.kind == SOP_KIND_STORAGE
            && a.peer_scp
            && object.class == Some(usize::from(a.class))
            && object.syntax == Some(usize::from(a.syntax))
    });
    let (Some(context), Some(path), Ok(sop)) = (
        context,
        object_path(&object.name),
        core::str::from_utf8(&object.sop),
    ) else {
        count_failed(job);
        BULK_ACTIVITY.store(true, Ordering::Relaxed);
        return true;
    };
    let sub_ctx = context.id;
    job.sub_id = job.sub_id.wrapping_add(1);
    let rq = dicom::build_cstore_rq(
        job.sub_id,
        dicom::STORAGE_CLASSES[usize::from(context.class)],
        sop,
        0,
    );
    // SOP Instance UID only, before the object leaves.
    audit_dicom_event(
        AuditAction::DataRead,
        "dicom_dataset",
        AuditResult::Success,
        Some(sop),
    );
    job.current = Some(Outgoing {
        path,
        ctx: sub_ctx,
        off: object.dataset_off,
        size: object.size,
        replaced: false,
    });
    if !queue_message(s, ci, sub_ctx, &rq, None) {
        return oom_close(s, ci, "cget-store-rq");
    }
    true
}

/// A new object was just stored at `path`: retrievals that found another
/// file there must not send this one with the old offsets.
unsafe fn mark_replaced(s: &mut DicomScpServerState, path: &str) {
    for job in s.conns.iter_mut().filter_map(|c| c.get_job.as_mut()) {
        for object in &mut job.found {
            if object_path(&object.name).as_deref() == Some(path) {
                object.replaced = true;
            }
        }
        if let Some(cur) = job.current.as_mut().filter(|c| c.path == path) {
            cur.replaced = true;
        }
    }
}

/// One more sub-operation failed: the object just taken from `found`.
fn count_failed(job: &mut GetJob) {
    job.ops.failed += 1;
    job.ops.remaining = job.ops.remaining.saturating_sub(1);
    if let Some(o) = job.found.get(job.sent.wrapping_sub(1)) {
        // Without memory for the list the count still tells.
        if job.failed.try_reserve(1).is_ok() {
            job.failed.push(o.sop.clone());
        }
    }
}

/// Queue the next part of the object being sent.
unsafe fn send_object_part(s: &mut DicomScpServerState, ci: usize) -> bool {
    let (peer_max, own_cap) = pdu_limits(s, ci);
    let c = &mut s.conns[ci];
    let Some(cur) = c.get_job.as_mut().and_then(|j| j.current.as_mut()) else {
        return true;
    };
    let n = (cur.size - cur.off).min(GET_READ_CHUNK as u64) as usize;
    let mut part: Vec<u8> = Vec::new();
    // Offsets are from the search; a different object under the same name
    // must not be spliced onto what the peer already has.
    let mut ok = !cur.replaced && part.try_reserve_exact(n).is_ok();
    if ok {
        part.resize(n, 0);
        ok = fs::read_file_chunk_path(&cur.path, cur.off as usize, &mut part) == Ok(n);
    }
    let ends = cur.off + n as u64 >= cur.size;
    let pdus = if ok {
        dicom::build_pdata_part(cur.ctx, false, &part, ends, peer_max, own_cap).ok()
    } else {
        None
    };
    part.fill(0);
    let queued = pdus.is_some_and(|p| c.out.load(p));
    if !queued {
        // Half a data set cannot be taken back: the association ends, so
        // the peer never takes the part it has for an object.
        logging::log_network(
            metrics::uptime_ticks(),
            "dicomscp",
            "c-get-failed",
            "object-unreadable",
            logging::LogOutcome::Failure,
            "abort-sent",
        );
        c.get_job = None;
        abort_conn(s, ci, dicom::ABORT_REASON_NOT_SPECIFIED);
        return true;
    }
    cur.off += n as u64;
    true
}

/// The peer's answer to the object just sent.
unsafe fn handle_cstore_rsp(
    s: &mut DicomScpServerState,
    ci: usize,
    cmd: &dicom::DimseCommand,
) -> bool {
    let out_idle = s.conns[ci].out.is_idle();
    let Some(job) = s.conns[ci].get_job.as_mut() else {
        return busy_close(s, ci);
    };
    let complete = out_idle && job.current.as_ref().is_some_and(|c| c.off >= c.size);
    if !complete || cmd.responded_to != job.sub_id || cmd.command_data_set_type != 0x0101 {
        return busy_close(s, ci);
    }
    job.current = None;
    match cmd.status {
        Some(dicom::STATUS_SUCCESS) => job.ops.completed += 1,
        // PS3.7 §C.4.2: 0001H and Bxxx are warnings - the object was taken.
        Some(0x0001 | 0xB000..=0xBFFF) => job.ops.warning += 1,
        _ => count_failed(job),
    }
    let done = job.ops.completed + job.ops.failed + job.ops.warning;
    job.ops.remaining = u16::try_from(job.found.len())
        .unwrap_or(u16::MAX)
        .saturating_sub(done);
    if job.ops.remaining == 0 {
        return true; // the final response follows
    }
    let (ctx, rsp) = (
        job.ctx,
        dicom::build_cget_rsp(
            job.message_id,
            dicom_file::STATUS_PENDING,
            job.ops,
            false,
            "",
        ),
    );
    if !queue_message(s, ci, ctx, &rsp, None) {
        return oom_close(s, ci, "cget-rsp");
    }
    true
}

/// Queue the final C-GET-RSP and end the job.
unsafe fn finish_get(
    s: &mut DicomScpServerState,
    ci: usize,
    status: u16,
    reason: &'static str,
) -> bool {
    let Some(job) = s.conns[ci].get_job.take() else {
        return true;
    };
    let list = if job.failed.is_empty() {
        None
    } else {
        dicom_file::failed_uid_list(&job.failed).ok()
    };
    let rsp = dicom::build_cget_rsp(job.message_id, status, job.ops, list.is_some(), reason);
    if !queue_message(s, ci, job.ctx, &rsp, list.as_deref()) {
        return oom_close(s, ci, "cget-rsp");
    }
    // Counts only.
    logging::log_network(
        metrics::uptime_ticks(),
        "dicomscp",
        "c-get",
        if job.found.is_empty() {
            "no-match"
        } else if job.ops.failed > 0 {
            "some-objects-not-sent"
        } else {
            "objects-sent"
        },
        if status == dicom::STATUS_SUCCESS {
            logging::LogOutcome::Success
        } else {
            logging::LogOutcome::Info
        },
        "final-rsp",
    );
    true
}

/// Answer a C-GET with one final failure / refusal response; `reason` as in
/// [`refuse_find_sop`].
unsafe fn refuse_get(
    s: &mut DicomScpServerState,
    ci: usize,
    ctx: u8,
    message_id: u16,
    status: u16,
    reason: &'static str,
) -> bool {
    let rsp = dicom::build_cget_rsp(message_id, status, dicom::SubOps::default(), false, reason);
    if !queue_message(s, ci, ctx, &rsp, None) {
        return oom_close(s, ci, "cget-rsp");
    }
    logging::log_network(
        metrics::uptime_ticks(),
        "dicomscp",
        "c-get-refused",
        reason,
        logging::LogOutcome::Denied,
        "rsp-failure",
    );
    audit_dicom_event(
        AuditAction::DataRead,
        "dicom_retrieve",
        AuditResult::Denied,
        None,
    );
    true
}

// ── Small helpers ───────────────────────────────────────────────────────────

/// An accepted presentation context by id.
fn find_context(s: &DicomScpServerState, ci: usize, ctx: u8) -> Option<AcceptedCtx> {
    let c = &s.conns[ci];
    c.accepted[..c.accepted_count]
        .iter()
        .find(|a| a.id == ctx)
        .copied()
}

/// SOP_KIND_* of an accepted presentation context.
fn lookup_context(s: &DicomScpServerState, ci: usize, ctx: u8) -> Option<u8> {
    find_context(s, ci, ctx).map(|a| a.kind)
}

/// Transfer syntax negotiated on `ctx` (Implicit VR when unknown: every
/// caller has already resolved the context through `lookup_context`).
fn context_ts(s: &DicomScpServerState, ci: usize, ctx: u8) -> &'static str {
    find_context(s, ci, ctx)
        .and_then(|a| dicom::STORAGE_SYNTAXES.get(usize::from(a.syntax)))
        .copied()
        .unwrap_or(dicom::TS_IMPLICIT_VR_LE)
}

/// (the peer's maximum PDU length, our own bound) for `build_pdata_part`.
fn pdu_limits(s: &DicomScpServerState, ci: usize) -> (u32, u32) {
    let peer_max = s.conns[ci].peer_max_pdu;
    let own = if peer_max == 0 {
        FIND_RSP_PDU_LEN
    } else {
        SCP_MAX_PDU_LEN
    };
    (peer_max, own)
}

/// Queue one DIMSE message on `out`: a command set and, when given, its
/// data set.  `false` = heap pressure or something still queued.
unsafe fn queue_message(
    s: &mut DicomScpServerState,
    ci: usize,
    ctx: u8,
    cmd_set: &[u8],
    data_set: Option<&[u8]>,
) -> bool {
    let (peer_max, own_cap) = pdu_limits(s, ci);
    let Ok(mut stream) = dicom::build_pdata_stream(ctx, true, cmd_set, peer_max, own_cap) else {
        return false;
    };
    if let Some(data) = data_set {
        let Ok(pdus) = dicom::build_pdata_stream(ctx, false, data, peer_max, own_cap) else {
            return false;
        };
        if stream.try_reserve(pdus.len()).is_err() {
            return false;
        }
        stream.extend_from_slice(&pdus);
    }
    s.conns[ci].out.load(stream)
}

/// Wrap a DIMSE command set in a single-PDV P-DATA-TF and queue it on TLS.
unsafe fn send_dimse(
    s: &mut DicomScpServerState,
    ci: usize,
    ctx: u8,
    cmd_set: &[u8],
) -> Result<(), ()> {
    match dicom::build_pdata(ctx, true, true, cmd_set) {
        Ok(pdu) => {
            s.conns[ci].tls.send_app_data(&pdu);
            Ok(())
        }
        Err(_) => Err(()),
    }
}

/// Queue an A-ABORT (service-provider source) and close once flushed.
unsafe fn abort_conn(s: &mut DicomScpServerState, ci: usize, reason: u8) {
    // A query dies with its association (matches are PHI: not kept).
    s.conns[ci].find_job = None;
    s.conns[ci].get_job = None;
    if !s.conns[ci].out.is_idle() {
        // Part of a C-FIND response PDU may already be on the wire; an
        // A-ABORT PDU written behind it would not parse.  Drop the rest and
        // close once what was sent has drained — the peer sees the close.
        s.conns[ci].out.reset();
        s.conns[ci].close_after_flush = true;
        return;
    }
    let ab = dicom::build_abort(dicom::ABORT_SOURCE_SERVICE_PROVIDER, reason);
    s.conns[ci].tls.send_app_data(&ab);
    s.conns[ci].close_after_flush = true;
    s.aborts_sent += 1;
}

/// The peer sent something other than C-CANCEL-RQ while a C-FIND was still
/// being answered.  No reply can be framed without corrupting the queued
/// responses, so the connection is closed; always returns false.
unsafe fn busy_close(s: &mut DicomScpServerState, ci: usize) -> bool {
    let tcp_idx = s.conns[ci].conn_idx;
    net::tcp_close(&mut s.server, tcp_idx);
    s.conns[ci].reset();
    logging::log_security(
        metrics::uptime_ticks(),
        "dicomscp",
        "protocol-violation",
        "pdu-during-c-find",
        logging::LogOutcome::Denied,
        "connection-closed",
    );
    audit_dicom_event(
        AuditAction::NetDeny,
        "dicom_dimse",
        AuditResult::Denied,
        None,
    );
    false
}

/// Heap-pressure close (mllpd.rs pattern): a network-controlled input drove
/// an allocation failure; keeping the socket would let a slow-loris peer
/// hold buffers per connection.  Hard close + security audit; always
/// returns false so callers can `return oom_close(...)`.
unsafe fn oom_close(s: &mut DicomScpServerState, ci: usize, what: &'static str) -> bool {
    let tcp_idx = s.conns[ci].conn_idx;
    net::tcp_close(&mut s.server, tcp_idx);
    s.conns[ci].reset();
    logging::log_security(
        metrics::uptime_ticks(),
        "dicomscp",
        "alloc-oom",
        what,
        logging::LogOutcome::Denied,
        "connection-closed-heap-pressure",
    );
    audit_dicom_event(AuditAction::NetDeny, "dicom_pdu", AuditResult::Denied, None);
    false
}

/// Map a DicomError to a static, content-free audit/log reason.  Variants
/// carry no payload bytes by construction.
fn parse_err_reason(e: dicom::DicomError) -> &'static str {
    match e {
        dicom::DicomError::TooShort => "too-short",
        dicom::DicomError::UnknownPduType => "unknown-pdu-type",
        dicom::DicomError::LengthMismatch => "length-mismatch",
        dicom::DicomError::AeTitleTooLong => "ae-title-too-long",
        dicom::DicomError::UidTooLong => "uid-too-long",
        dicom::DicomError::AssociationRejected => "association-rejected",
        dicom::DicomError::CFindFailed => "cfind-failed",
        dicom::DicomError::Truncated => "truncated",
        dicom::DicomError::Oversize => "oversize",
        dicom::DicomError::Malformed => "malformed",
    }
}

/// Append to the tamper-evident audit chain (mllpd.rs pattern).  `uid` is
/// the SOP Instance UID for store events — message METADATA cleared for
/// audit correlation, never data-set bytes; everything else hashes the
/// fixed resource label only.
fn audit_dicom_event(
    action: AuditAction,
    resource: &'static str,
    result: AuditResult,
    uid: Option<&str>,
) {
    let hash_input = uid.map_or_else(|| resource.as_bytes(), str::as_bytes);
    AUDIT_LOG.log(AuditEntry {
        timestamp: 0,
        user_id: 0,
        action,
        resource,
        result,
        data_hash: crc32(hash_input),
        prev_entry_hash: [0u8; 32],
    });
}
