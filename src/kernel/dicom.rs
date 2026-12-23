//! DICOM network services — DIMSE PDU builders for NexusAI OS.
//!
//! Implements the DICOM Upper Layer Protocol (ULP) and DIMSE command set
//! needed for medical device integration.  `no_std + alloc`.
//!
//! # Supported services
//!
//! | Service     | Role    | Description                          |
//! |-------------|---------|--------------------------------------|
//! | C-ECHO      | SCU/SCP | Verification (ping)                  |
//! | C-STORE     | SCU/SCP | Push/receive a composite SOP Instance |
//! | C-FIND      | SCU/SCP | Query (SCP: Study Root, 2026-12-12)  |
//! | A-ASSOCIATE | both    | Connection setup / teardown          |
//! | A-RELEASE   | both    | Graceful connection release          |
//!
//! # Wire format references
//!
//! - DICOM PS3.7 (Message Exchange)
//! - DICOM PS3.8 (Network Communication Support)
//! - DICOM PS3.15 §7 (Security Profiles — TLS recommended externally)
//!
//! # Security note
//!
//! DICOM connections MUST be protected by TLS (DICOM PS3.15 Secure Transport
//! Profile) in production deployments.  This module builds raw DIMSE PDUs; the
//! caller is responsible for wrapping them in a TLS session via `tls_client`.

#![allow(dead_code)]

extern crate alloc;
use alloc::string::String;
use alloc::vec::Vec;

// ─── PDU type codes (DICOM PS3.8 §9.3) ──────────────────────────────────────

pub const PDU_A_ASSOCIATE_RQ: u8 = 0x01;
pub const PDU_A_ASSOCIATE_AC: u8 = 0x02;
pub const PDU_A_ASSOCIATE_RJ: u8 = 0x03;
pub const PDU_P_DATA_TF: u8 = 0x04;
pub const PDU_A_RELEASE_RQ: u8 = 0x05;
pub const PDU_A_RELEASE_RP: u8 = 0x06;
pub const PDU_A_ABORT: u8 = 0x07;

// ─── Well-known Transfer Syntax UIDs ─────────────────────────────────────────

/// Implicit VR Little Endian (default DICOM transfer syntax).
pub const TS_IMPLICIT_VR_LE: &str = "1.2.840.10008.1.2";
/// Explicit VR Little Endian.
pub const TS_EXPLICIT_VR_LE: &str = "1.2.840.10008.1.2.1";
/// JPEG Baseline (Process 1).
pub const TS_JPEG_BASELINE: &str = "1.2.840.10008.1.2.4.50";
/// JPEG Lossless (Process 14).
pub const TS_JPEG_LOSSLESS: &str = "1.2.840.10008.1.2.4.57";
/// JPEG Lossless, First-Order Prediction (Process 14, Selection Value 1).
pub const TS_JPEG_LOSSLESS_SV1: &str = "1.2.840.10008.1.2.4.70";
/// RLE Lossless.
pub const TS_RLE_LOSSLESS: &str = "1.2.840.10008.1.2.5";
/// JPEG 2000 Lossless.
pub const TS_JPEG2000_LOSSLESS: &str = "1.2.840.10008.1.2.4.90";
/// JPEG 2000 (lossless or lossy).
pub const TS_JPEG2000: &str = "1.2.840.10008.1.2.4.91";
/// JPEG-LS Lossless.
pub const TS_JPEG_LS_LOSSLESS: &str = "1.2.840.10008.1.2.4.80";
/// JPEG-LS Near-Lossless.
pub const TS_JPEG_LS_NEAR: &str = "1.2.840.10008.1.2.4.81";

/// Transfer syntaxes taken for storage, in order of preference.  The
/// position is the per-context code the listener keeps.
///
/// Implicit VR comes first (every peer must offer it), then Explicit VR.
/// JPEG-LS and JPEG 2000 (2026-12-23) are stored byte for byte and can be
/// queried and retrieved; this device has no decoder for them, so device
/// Python refuses their pixels (DC02).
pub const STORAGE_SYNTAXES: [&str; 10] = [
    TS_IMPLICIT_VR_LE,
    TS_EXPLICIT_VR_LE,
    TS_JPEG_BASELINE,
    TS_JPEG_LOSSLESS,
    TS_JPEG_LOSSLESS_SV1,
    TS_RLE_LOSSLESS,
    TS_JPEG_LS_LOSSLESS,
    TS_JPEG_LS_NEAR,
    TS_JPEG2000_LOSSLESS,
    TS_JPEG2000,
];

// ─── Well-known SOP Class UIDs ────────────────────────────────────────────────

/// Verification SOP Class (C-ECHO).
pub const SOP_VERIFICATION: &str = "1.2.840.10008.1.1";
/// Digital X-Ray Image — For Presentation.
pub const SOP_DIGITAL_XR: &str = "1.2.840.10008.5.1.4.1.1.1.1";
/// Computed Tomography Image Storage.
pub const SOP_CT_IMAGE: &str = "1.2.840.10008.5.1.4.1.1.2";
/// Magnetic Resonance Image Storage.
pub const SOP_MR_IMAGE: &str = "1.2.840.10008.5.1.4.1.1.4";
/// Secondary Capture Image Storage.
pub const SOP_SECONDARY_CAPTURE: &str = "1.2.840.10008.5.1.4.1.1.7";
/// 12-lead ECG Waveform Storage.
pub const SOP_TWELVE_LEAD_ECG: &str = "1.2.840.10008.5.1.4.1.1.9.1.1";
/// Ambulatory ECG Waveform Storage.
pub const SOP_AMBULATORY_ECG: &str = "1.2.840.10008.5.1.4.1.1.9.1.3";
/// Cardiac Electrophysiology Waveform Storage (labelled blood pressure until
/// 2026-12-23).
pub const SOP_CARDIAC_EP_WAVEFORM: &str = "1.2.840.10008.5.1.4.1.1.9.3.1";
/// Patient Study Query/Retrieve.
pub const SOP_PATIENT_ROOT_QR: &str = "1.2.840.10008.5.1.4.1.2.1.1";
/// Study Root Query/Retrieve — FIND.
pub const SOP_STUDY_ROOT_FIND: &str = "1.2.840.10008.5.1.4.1.2.2.1";
/// Modality Worklist Information Model - FIND (2026-12-13; the listener
/// accepts it only in a build that also has the HL7 order store).
pub const SOP_MODALITY_WORKLIST_FIND: &str = "1.2.840.10008.5.1.4.31";
/// Study Root Query/Retrieve Information Model - GET (2026-12-23).
pub const SOP_STUDY_ROOT_GET: &str = "1.2.840.10008.5.1.4.1.2.2.3";

/// Storage SOP classes the listener takes (PS3.4 Annex B, 2026-12-23;
/// Secondary Capture alone before): images and, since the same day, reports,
/// waveforms and radiotherapy objects.  No video, presentation states or
/// segmentations.  An object is kept as it arrived and never interpreted by
/// the kernel (an app reads the file), so a new line here needs no new code.
pub const STORAGE_CLASSES: [&str; 81] = [
    SOP_SECONDARY_CAPTURE,
    "1.2.840.10008.5.1.4.1.1.7.1", // Multi-frame Single Bit SC
    "1.2.840.10008.5.1.4.1.1.7.2", // Multi-frame Grayscale Byte SC
    "1.2.840.10008.5.1.4.1.1.7.3", // Multi-frame Grayscale Word SC
    "1.2.840.10008.5.1.4.1.1.7.4", // Multi-frame True Color SC
    "1.2.840.10008.5.1.4.1.1.1",   // Computed Radiography
    SOP_DIGITAL_XR,
    "1.2.840.10008.5.1.4.1.1.1.1.1", // Digital X-Ray, For Processing
    "1.2.840.10008.5.1.4.1.1.1.2",   // Digital Mammography, For Presentation
    "1.2.840.10008.5.1.4.1.1.1.2.1", // Digital Mammography, For Processing
    "1.2.840.10008.5.1.4.1.1.1.3",   // Digital Intra-Oral, For Presentation
    "1.2.840.10008.5.1.4.1.1.1.3.1", // Digital Intra-Oral, For Processing
    SOP_CT_IMAGE,
    "1.2.840.10008.5.1.4.1.1.2.1", // Enhanced CT
    SOP_MR_IMAGE,
    "1.2.840.10008.5.1.4.1.1.4.1",      // Enhanced MR
    "1.2.840.10008.5.1.4.1.1.6.1",      // Ultrasound
    "1.2.840.10008.5.1.4.1.1.3.1",      // Ultrasound Multi-frame
    "1.2.840.10008.5.1.4.1.1.12.1",     // X-Ray Angiographic
    "1.2.840.10008.5.1.4.1.1.12.1.1",   // Enhanced XA
    "1.2.840.10008.5.1.4.1.1.12.2",     // X-Ray Radiofluoroscopic
    "1.2.840.10008.5.1.4.1.1.12.2.1",   // Enhanced XRF
    "1.2.840.10008.5.1.4.1.1.13.1.3",   // Breast Tomosynthesis
    "1.2.840.10008.5.1.4.1.1.20",       // Nuclear Medicine
    "1.2.840.10008.5.1.4.1.1.128",      // Positron Emission Tomography
    "1.2.840.10008.5.1.4.1.1.130",      // Enhanced PET
    "1.2.840.10008.5.1.4.1.1.77.1.1",   // VL Endoscopic
    "1.2.840.10008.5.1.4.1.1.77.1.2",   // VL Microscopic
    "1.2.840.10008.5.1.4.1.1.77.1.3",   // VL Slide-Coordinates Microscopic
    "1.2.840.10008.5.1.4.1.1.77.1.4",   // VL Photographic
    "1.2.840.10008.5.1.4.1.1.77.1.5.1", // Ophthalmic Photography 8 Bit
    "1.2.840.10008.5.1.4.1.1.77.1.5.2", // Ophthalmic Photography 16 Bit
    "1.2.840.10008.5.1.4.1.1.77.1.5.4", // Ophthalmic Tomography
    "1.2.840.10008.5.1.4.1.1.77.1.6",   // VL Whole Slide Microscopy
    // Reports and documents.
    "1.2.840.10008.5.1.4.1.1.88.11", // Basic Text SR
    "1.2.840.10008.5.1.4.1.1.88.22", // Enhanced SR
    "1.2.840.10008.5.1.4.1.1.88.33", // Comprehensive SR
    "1.2.840.10008.5.1.4.1.1.88.34", // Comprehensive 3D SR
    "1.2.840.10008.5.1.4.1.1.88.35", // Extensible SR
    "1.2.840.10008.5.1.4.1.1.88.40", // Procedure Log
    "1.2.840.10008.5.1.4.1.1.88.50", // Mammography CAD SR
    "1.2.840.10008.5.1.4.1.1.88.59", // Key Object Selection
    "1.2.840.10008.5.1.4.1.1.88.65", // Chest CAD SR
    "1.2.840.10008.5.1.4.1.1.88.67", // X-Ray Radiation Dose SR
    "1.2.840.10008.5.1.4.1.1.88.68", // Radiopharmaceutical Radiation Dose SR
    "1.2.840.10008.5.1.4.1.1.88.69", // Colon CAD SR
    "1.2.840.10008.5.1.4.1.1.88.70", // Implantation Plan SR
    "1.2.840.10008.5.1.4.1.1.88.71", // Acquisition Context SR
    "1.2.840.10008.5.1.4.1.1.88.72", // Simplified Adult Echo SR
    "1.2.840.10008.5.1.4.1.1.88.73", // Patient Radiation Dose SR
    "1.2.840.10008.5.1.4.1.1.88.74", // Planned Imaging Agent Administration SR
    "1.2.840.10008.5.1.4.1.1.88.75", // Performed Imaging Agent Administration SR
    "1.2.840.10008.5.1.4.1.1.88.76", // Enhanced X-Ray Radiation Dose SR
    "1.2.840.10008.5.1.4.1.1.88.77", // Waveform Annotation SR
    "1.2.840.10008.5.1.4.1.1.104.1", // Encapsulated PDF
    "1.2.840.10008.5.1.4.1.1.104.2", // Encapsulated CDA
    // Waveforms.
    SOP_TWELVE_LEAD_ECG,
    "1.2.840.10008.5.1.4.1.1.9.1.2", // General ECG
    SOP_AMBULATORY_ECG,
    "1.2.840.10008.5.1.4.1.1.9.1.4", // General 32-bit ECG
    "1.2.840.10008.5.1.4.1.1.9.2.1", // Hemodynamic
    SOP_CARDIAC_EP_WAVEFORM,
    "1.2.840.10008.5.1.4.1.1.9.4.1", // Basic Voice Audio
    "1.2.840.10008.5.1.4.1.1.9.4.2", // General Audio
    "1.2.840.10008.5.1.4.1.1.9.5.1", // Arterial Pulse
    "1.2.840.10008.5.1.4.1.1.9.6.1", // Respiratory
    "1.2.840.10008.5.1.4.1.1.9.6.2", // Multi-channel Respiratory
    "1.2.840.10008.5.1.4.1.1.9.7.1", // Routine Scalp EEG
    "1.2.840.10008.5.1.4.1.1.9.7.2", // Electromyogram
    "1.2.840.10008.5.1.4.1.1.9.7.3", // Electrooculogram
    "1.2.840.10008.5.1.4.1.1.9.7.4", // Sleep EEG
    "1.2.840.10008.5.1.4.1.1.9.8.1", // Body Position
    // Radiotherapy (the first generation, 481.1 to 481.9).
    "1.2.840.10008.5.1.4.1.1.481.1", // RT Image
    "1.2.840.10008.5.1.4.1.1.481.2", // RT Dose
    "1.2.840.10008.5.1.4.1.1.481.3", // RT Structure Set
    "1.2.840.10008.5.1.4.1.1.481.4", // RT Beams Treatment Record
    "1.2.840.10008.5.1.4.1.1.481.5", // RT Plan
    "1.2.840.10008.5.1.4.1.1.481.6", // RT Brachy Treatment Record
    "1.2.840.10008.5.1.4.1.1.481.7", // RT Treatment Summary Record
    "1.2.840.10008.5.1.4.1.1.481.8", // RT Ion Plan
    "1.2.840.10008.5.1.4.1.1.481.9", // RT Ion Beams Treatment Record
];

/// Position of a SOP class in [`STORAGE_CLASSES`], `None` when not taken.
#[must_use]
pub fn storage_class_index(uid: &str) -> Option<usize> {
    STORAGE_CLASSES.iter().position(|c| *c == uid)
}

/// Modality Performed Procedure Step Storage.
pub const SOP_MPPS: &str = "1.2.840.10008.3.1.2.3.3";

// ─── Error type ───────────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DicomError {
    /// Buffer too short.
    TooShort,
    /// PDU type field is unknown.
    UnknownPduType,
    /// PDU length field inconsistent.
    LengthMismatch,
    /// AE title exceeds 16 bytes.
    AeTitleTooLong,
    /// UID string exceeds 64 bytes (DICOM limit).
    UidTooLong,
    /// Association was rejected (result != 0).
    AssociationRejected,
    /// C-FIND status indicates failure.
    CFindFailed,
    /// Buffer was truncated relative to declared length.
    Truncated,
    /// PDU/payload exceeds the implementation hard cap (defends against
    /// attacker-supplied lengths that would otherwise drive OOM / DoS).
    Oversize,
    /// Structurally invalid PDU/item/element (SCP-side inbound parsing):
    /// wrong field width, missing mandatory item, non-UID charset, …
    Malformed,
}

// ─── Hard limits ──────────────────────────────────────────────────────────────

/// Maximum PDU body length we will accept or emit.
///
/// DICOM PS3.8 allows up to `u32::MAX`, but a network peer can advertise a
/// length up to 4 GiB which would either exhaust memory or wrap a 32-bit add
/// in older callers.  16 MiB is well above any sane DIMSE PDU and matches
/// common PACS deployments.
pub const MAX_PDU_LEN: usize = 16 * 1024 * 1024;

// ─── AE Title helpers ─────────────────────────────────────────────────────────

/// Pad an AE title to exactly 16 bytes with trailing spaces.
///
/// DICOM PS3.8 §C.1: AE titles are 16-byte fixed fields, space-padded.
/// Returns `Err` if the title exceeds 16 bytes.
pub fn pad_ae_title(title: &str) -> Result<[u8; 16], DicomError> {
    let b = title.as_bytes();
    if b.len() > 16 {
        return Err(DicomError::AeTitleTooLong);
    }
    let mut out = [b' '; 16];
    out[..b.len()].copy_from_slice(b);
    Ok(out)
}

// ─── A-ASSOCIATE-RQ builder ───────────────────────────────────────────────────

/// Parameters for an A-ASSOCIATE-RQ PDU.
pub struct AssociateRqParams<'a> {
    /// Calling AE Title (this device).
    pub calling_ae: &'a str,
    /// Called AE Title (remote PACS/server).
    pub called_ae: &'a str,
    /// Presentation contexts to propose (one per SOP class + transfer syntax).
    pub pres_contexts: &'a [PresContextProposal<'a>],
    /// Proposed maximum PDU receive length (bytes).  0 = unlimited.
    pub max_pdu_length: u32,
}

/// A proposed presentation context in an A-ASSOCIATE-RQ.
pub struct PresContextProposal<'a> {
    /// Presentation context ID (must be odd: 1, 3, 5, …).
    pub id: u8,
    /// Abstract syntax UID (SOP class).
    pub abstract_syntax: &'a str,
    /// Proposed transfer syntax UIDs (at least one; typically TS_EXPLICIT_VR_LE).
    pub transfer_syntaxes: &'a [&'a str],
}

/// Build a DICOM A-ASSOCIATE-RQ PDU.
///
/// Returns raw bytes ready to be sent over a TCP socket (wrapped in TLS in
/// production).
pub fn build_associate_rq(params: &AssociateRqParams<'_>) -> Result<Vec<u8>, DicomError> {
    let calling = pad_ae_title(params.calling_ae)?;
    let called = pad_ae_title(params.called_ae)?;

    let mut variable: Vec<u8> = Vec::new();

    // ── Application Context (item type 0x10) ─────────────────────────────────
    write_item(&mut variable, 0x10, b"1.2.840.10008.3.1.1.1")?; // Application Context UID

    // ── Presentation Context items (type 0x20) ────────────────────────────────
    for pc in params.pres_contexts {
        let mut pc_body: Vec<u8> = Vec::new();
        pc_body.push(pc.id); // Presentation Context ID
        pc_body.push(0x00); // reserved
        pc_body.push(0x00); // result/reason (0 in RQ)
        pc_body.push(0x00); // reserved
                            // Abstract Syntax sub-item (0x30)
        let abs = pc.abstract_syntax.as_bytes();
        if abs.len() > 64 {
            return Err(DicomError::UidTooLong);
        }
        write_item(&mut pc_body, 0x30, abs)?;
        // Transfer Syntax sub-items (0x40)
        for ts in pc.transfer_syntaxes {
            let tb = ts.as_bytes();
            if tb.len() > 64 {
                return Err(DicomError::UidTooLong);
            }
            write_item(&mut pc_body, 0x40, tb)?;
        }
        write_item(&mut variable, 0x20, &pc_body)?;
    }

    // ── User Information (0x50) ───────────────────────────────────────────────
    let mut user_info: Vec<u8> = Vec::new();
    // Maximum PDU Length sub-item (0x51).  Fixed 2026-09-12: the previous
    // hand-rolled encoding emitted a 9-byte sub-item ([0x51,0,0,0,4,…]) whose
    // length field read 0 — non-compliant per PS3.8 §D.1.1 and rejected by
    // strict SCPs; now routed through the shared helper.
    write_max_pdu_sub_item(&mut user_info, params.max_pdu_length);
    write_item(&mut variable, 0x50, &user_info)?;

    // ── Fixed PDU header (DICOM PS3.8 §9.3.2) ────────────────────────────────
    // Protocol version (2) + reserved (2) + called AE (16) + calling AE (16) + reserved (32)
    let mut fixed: Vec<u8> = Vec::new();
    fixed
        .try_reserve_exact(68)
        .map_err(|_| DicomError::Oversize)?;
    fixed.extend_from_slice(&[0x00, 0x01]); // protocol version = 1
    fixed.extend_from_slice(&[0x00, 0x00]); // reserved
    fixed.extend_from_slice(&called); // called AE title
    fixed.extend_from_slice(&calling); // calling AE title
    fixed.extend_from_slice(&[0u8; 32]); // reserved (application context name placeholder)

    let body_len_usize = fixed.len() + variable.len();
    if body_len_usize > MAX_PDU_LEN || body_len_usize > u32::MAX as usize {
        return Err(DicomError::Oversize);
    }
    let body_len = body_len_usize as u32;
    let total = 6usize
        .checked_add(body_len_usize)
        .ok_or(DicomError::Oversize)?;
    let mut out: Vec<u8> = Vec::new();
    out.try_reserve_exact(total)
        .map_err(|_| DicomError::Oversize)?;
    out.push(PDU_A_ASSOCIATE_RQ);
    out.push(0x00); // reserved
    push_u32(&mut out, body_len);
    out.extend_from_slice(&fixed);
    out.extend_from_slice(&variable);
    Ok(out)
}

// ─── A-ASSOCIATE-AC decoder ───────────────────────────────────────────────────

/// Whether an inbound PDU is an A-ASSOCIATE-AC (accepted).
///
/// Inherits the bounds checks from `decode_pdu` so an attacker cannot supply
/// a 4 GiB length field and have us trust the type byte without validating
/// the rest of the framing.
pub fn is_associate_accepted(buf: &[u8]) -> Result<bool, DicomError> {
    let (pdu_type, _body, _consumed) = decode_pdu(buf)?;
    match pdu_type {
        PDU_A_ASSOCIATE_AC => Ok(true),
        PDU_A_ASSOCIATE_RJ => Err(DicomError::AssociationRejected),
        _ => Err(DicomError::UnknownPduType),
    }
}

// ─── A-RELEASE builders ───────────────────────────────────────────────────────

/// Build an A-RELEASE-RQ PDU (PS3.8 §9.3.6).
pub fn build_release_rq() -> Vec<u8> {
    build_release_pdu(PDU_A_RELEASE_RQ)
}

/// Build an A-RELEASE-RP PDU (PS3.8 §9.3.7).
pub fn build_release_rp() -> Vec<u8> {
    build_release_pdu(PDU_A_RELEASE_RP)
}

fn build_release_pdu(pdu_type: u8) -> Vec<u8> {
    let mut out = Vec::with_capacity(10);
    out.push(pdu_type);
    out.push(0x00); // reserved
    push_u32(&mut out, 4); // length = 4
    push_u32(&mut out, 0); // reserved
    out
}

// ─── P-DATA-TF builder ────────────────────────────────────────────────────────

/// Wrap a DIMSE command or data payload in a P-DATA-TF PDU.
///
/// `pres_context_id` must match one accepted in the A-ASSOCIATE-AC.
/// `is_command` — true for a DIMSE command dataset, false for data.
/// `is_last` — true if this is the last fragment of this dataset.
pub fn build_pdata(
    pres_context_id: u8,
    is_command: bool,
    is_last: bool,
    payload: &[u8],
) -> Result<Vec<u8>, DicomError> {
    // Reject payloads that either exceed our hard cap or would overflow when
    // the +2/+4 PDV/PDU framing bytes are added (silent u32 truncation here
    // would yield a wire-desync / parser-confusion primitive).
    if payload.len() > MAX_PDU_LEN {
        return Err(DicomError::Oversize);
    }
    // u32::MAX - 6 reserves room for the +2 (PDV header) and +4 (PDU body
    // length field) without wrapping.
    if payload.len() > (u32::MAX as usize).saturating_sub(6) {
        return Err(DicomError::Oversize);
    }

    // PDV item: 4-byte item length + 1-byte pres_context_id + 1-byte flags + data
    let pdv_data_len = payload.len() as u32;
    let pdv_item_len = pdv_data_len.checked_add(2).ok_or(DicomError::Oversize)?;
    let pdu_body_len = pdv_item_len.checked_add(4).ok_or(DicomError::Oversize)?;

    let mut message_control = 0u8;
    if is_command {
        message_control |= 0x01;
    }
    if is_last {
        message_control |= 0x02;
    }

    let total_capacity = 6usize
        .checked_add(pdu_body_len as usize)
        .ok_or(DicomError::Oversize)?;
    let mut out: Vec<u8> = Vec::new();
    out.try_reserve_exact(total_capacity)
        .map_err(|_| DicomError::Oversize)?;
    out.push(PDU_P_DATA_TF);
    out.push(0x00); // reserved
    push_u32(&mut out, pdu_body_len);
    // PDV item header
    push_u32(&mut out, pdv_item_len);
    out.push(pres_context_id);
    out.push(message_control);
    out.extend_from_slice(payload);
    Ok(out)
}

// ─── DIMSE command builders ───────────────────────────────────────────────────
//
// DIMSE command datasets are encoded as a flat sequence of (tag, VR, length,
// value) elements in the Implicit VR Little Endian transfer syntax.

/// Build a C-ECHO-RQ DIMSE command dataset (PS3.7 §9.3.5).
///
/// The dataset is ready to embed in a P-DATA-TF PDU.
pub fn build_cecho_rq(message_id: u16) -> Vec<u8> {
    let mut ds = Vec::new();
    // (0000,0002) AffectedSOPClassUID = Verification
    write_dimse_ui(&mut ds, 0x0000, 0x0002, SOP_VERIFICATION);
    // (0000,0100) CommandField = 0x0030 (C-ECHO-RQ)
    write_dimse_us(&mut ds, 0x0000, 0x0100, 0x0030);
    // (0000,0110) MessageID
    write_dimse_us(&mut ds, 0x0000, 0x0110, message_id);
    // (0000,0800) CommandDataSetType = 0x0101 (no dataset)
    write_dimse_us(&mut ds, 0x0000, 0x0800, 0x0101);
    // Patch in total command group length at (0000,0000)
    prepend_group_length(&mut ds);
    ds
}

/// Build a C-STORE-RQ DIMSE command dataset (PS3.7 §9.3.1).
///
/// `sop_class_uid` — the SOP Class UID of the object being stored.
/// `sop_instance_uid` — the SOP Instance UID.
/// `priority` — 0x0002 = low, 0x0000 = medium, 0x0001 = high.
pub fn build_cstore_rq(
    message_id: u16,
    sop_class_uid: &str,
    sop_instance_uid: &str,
    priority: u16,
) -> Vec<u8> {
    let mut ds = Vec::new();
    // (0000,0002) AffectedSOPClassUID
    write_dimse_ui(&mut ds, 0x0000, 0x0002, sop_class_uid);
    // (0000,0100) CommandField = 0x0001 (C-STORE-RQ)
    write_dimse_us(&mut ds, 0x0000, 0x0100, 0x0001);
    // (0000,0110) MessageID
    write_dimse_us(&mut ds, 0x0000, 0x0110, message_id);
    // (0000,0700) Priority
    write_dimse_us(&mut ds, 0x0000, 0x0700, priority);
    // (0000,0800) CommandDataSetType = 0x0000 (dataset follows)
    write_dimse_us(&mut ds, 0x0000, 0x0800, 0x0000);
    // (0000,1000) AffectedSOPInstanceUID
    write_dimse_ui(&mut ds, 0x0000, 0x1000, sop_instance_uid);
    prepend_group_length(&mut ds);
    ds
}

/// Build a C-FIND-RQ DIMSE command dataset (PS3.7 §9.3.2).
///
/// `sop_class_uid` should be one of the Query/Retrieve SOP classes
/// (e.g. `SOP_PATIENT_ROOT_QR` or `SOP_STUDY_ROOT_FIND`).
pub fn build_cfind_rq(message_id: u16, sop_class_uid: &str) -> Vec<u8> {
    let mut ds = Vec::new();
    // (0000,0002) AffectedSOPClassUID
    write_dimse_ui(&mut ds, 0x0000, 0x0002, sop_class_uid);
    // (0000,0100) CommandField = 0x0020 (C-FIND-RQ)
    write_dimse_us(&mut ds, 0x0000, 0x0100, 0x0020);
    // (0000,0110) MessageID
    write_dimse_us(&mut ds, 0x0000, 0x0110, message_id);
    // (0000,0600) MoveDestination — not used in C-FIND
    // (0000,0700) Priority = medium
    write_dimse_us(&mut ds, 0x0000, 0x0700, 0x0000);
    // (0000,0800) CommandDataSetType = 0x0000 (identifier dataset follows)
    write_dimse_us(&mut ds, 0x0000, 0x0800, 0x0000);
    prepend_group_length(&mut ds);
    ds
}

/// Build a C-FIND Identifier dataset for a Patient-level query.
///
/// Supply `patient_id` (0010,0020), `patient_name` (0010,0010), and
/// optional `modality` (0008,0060).  Empty strings act as wildcards.
pub fn build_cfind_patient_identifier(
    patient_id: &str,
    patient_name: &str,
    modality: Option<&str>,
) -> Vec<u8> {
    let mut ds = Vec::new();
    // Query/Retrieve Level = PATIENT
    write_dimse_cs(&mut ds, 0x0008, 0x0052, "PATIENT");
    if let Some(m) = modality {
        write_dimse_cs(&mut ds, 0x0008, 0x0060, m);
    }
    // PatientName (0010,0010) LO
    write_dimse_lo(&mut ds, 0x0010, 0x0010, patient_name);
    // PatientID (0010,0020) LO
    write_dimse_lo(&mut ds, 0x0010, 0x0020, patient_id);
    ds
}

// ─── PDU decoder helper ───────────────────────────────────────────────────────

/// Parse the PDU type and body from a raw receive buffer.
///
/// Returns `(pdu_type, body_slice, consumed_bytes)`.
pub fn decode_pdu<'a>(buf: &'a [u8]) -> Result<(u8, &'a [u8], usize), DicomError> {
    if buf.len() < 6 {
        return Err(DicomError::TooShort);
    }
    let pdu_type = buf[0];
    let length = u32::from_be_bytes([buf[2], buf[3], buf[4], buf[5]]) as usize;
    if length > MAX_PDU_LEN {
        return Err(DicomError::Oversize);
    }
    // Defensive: on 32-bit `6 + length` could wrap.  We're 64-bit, but the
    // checked add costs nothing and protects against future porting.
    let total = 6usize.checked_add(length).ok_or(DicomError::Oversize)?;
    if buf.len() < total {
        return Err(DicomError::Truncated);
    }
    Ok((pdu_type, &buf[6..total], total))
}

// ─── SCP-side: A-ASSOCIATE-RQ parser (DICOM PS3.8 §9.3.2) ───────────────────
//
// Everything below this point serves the responder (SCP) role implemented by
// `dicom_scp.rs`.  All parsers are streaming-safe: they operate on ONE
// complete PDU body already framed by `decode_pdu`, never trust a peer-
// supplied length without a bounds check, and bound every allocation
// (presentation contexts, transfer syntaxes, UID strings) so a hostile
// A-ASSOCIATE-RQ cannot drive unbounded heap growth (IEC 62443-4-2 CR 7.1).

/// Maximum presentation contexts parsed from one inbound A-ASSOCIATE-RQ.
///
/// Context ids are odd and one byte wide, so 128 is every context a peer
/// can propose (PS3.8 §9.3.2.2).  It was 8 until 2026-12-23, and one more
/// REJECTED the association: storage clients that offer their whole list of
/// image classes (DCMTK, most PACS) could not connect at all.  The listener
/// caps the PDU at 64 KiB, which bounds what these limits can allocate.
pub const MAX_PARSED_PRES_CONTEXTS: usize = 128;

/// Transfer syntax UIDs retained per presentation context.  More than this
/// are read past: a long offer is no reason to refuse the association.
pub const MAX_PARSED_TRANSFER_SYNTAXES: usize = 64;

/// Maximum byte length of a parsed UID (DICOM PS3.5 hard limit).
pub const MAX_UID_LEN: usize = 64;

/// One parsed presentation context from an A-ASSOCIATE-RQ (type 0x20 item).
#[derive(Debug)]
pub struct ParsedPresContext {
    /// Presentation context ID (odd per PS3.8 §7.1.1.13; not enforced here).
    pub id: u8,
    /// Abstract syntax UID (= the SOP class being negotiated).
    pub abstract_syntax: String,
    /// Proposed transfer syntax UIDs (at least one, else Malformed).
    pub transfer_syntaxes: Vec<String>,
}

/// Parsed A-ASSOCIATE-RQ body (PS3.8 §9.3.2).
#[derive(Debug)]
pub struct AssociateRq {
    /// Protocol version field (must be 0x0001; enforced by the caller so the
    /// A-ASSOCIATE-RJ "protocol-version-not-supported" path stays available).
    pub protocol_version: u16,
    /// Called AE Title — raw 16-byte field, space-padded.
    pub called_ae: [u8; 16],
    /// Calling AE Title — raw 16-byte field, space-padded.
    pub calling_ae: [u8; 16],
    /// Proposed presentation contexts (≤ MAX_PARSED_PRES_CONTEXTS).
    pub pres_contexts: Vec<ParsedPresContext>,
    /// Peer-advertised maximum PDU receive length (0 = unlimited per PS3.8
    /// §D.1 when the 0x51 sub-item is absent).
    pub max_pdu_length: u32,
    /// SCP/SCU role selections (sub-item 0x54, PS3.7 §D.3.3.4) for storage
    /// classes this listener takes; a C-GET client sends them so that WE may
    /// send C-STORE to it.
    pub roles: Vec<RoleSelection>,
}

/// One SCP/SCU role selection, limited to [`STORAGE_CLASSES`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RoleSelection {
    /// Index into [`STORAGE_CLASSES`].
    pub class: usize,
    /// The association requestor acts as SCU of the class.
    pub scu: bool,
    /// The association requestor acts as SCP of the class.
    pub scp: bool,
}

/// `uid-length(2) uid scu-role(1) scp-role(1)`; `Ok(None)` for a class the
/// listener does not store.
fn parse_role(sub: &[u8]) -> Result<Option<RoleSelection>, DicomError> {
    let uid_len = usize::from(u16::from_be_bytes([
        *sub.first().ok_or(DicomError::TooShort)?,
        *sub.get(1).ok_or(DicomError::TooShort)?,
    ]));
    if sub.len() != uid_len + 4 {
        return Err(DicomError::Malformed);
    }
    let uid = parse_uid(&sub[2..2 + uid_len])?;
    Ok(storage_class_index(&uid).map(|class| RoleSelection {
        class,
        scu: sub[2 + uid_len] == 1,
        scp: sub[3 + uid_len] == 1,
    }))
}

/// Trim an AE title fixed field to a `&str` (trailing space pad stripped).
///
/// Returns `""` for non-ASCII content rather than lossy-decoding — AE titles
/// are DICOM PS3.8 §C.1 default-repertoire strings; anything else is a
/// protocol violation we refuse to echo into logs.
pub fn ae_title_str(ae: &[u8; 16]) -> &str {
    let mut end = 16;
    while end > 0 && ae[end - 1] == b' ' {
        end -= 1;
    }
    core::str::from_utf8(&ae[..end]).unwrap_or("")
}

/// Parse the body of an A-ASSOCIATE-RQ PDU.
///
/// `body` must be the PDU body exactly as returned by `decode_pdu` (i.e. the
/// 6-byte PDU header already stripped).  Unknown item types are skipped per
/// PS3.8 extensibility rules; at least one presentation context is required.
pub fn parse_associate_rq(body: &[u8]) -> Result<AssociateRq, DicomError> {
    // Fixed part: version(2) + reserved(2) + called(16) + calling(16) + reserved(32).
    if body.len() < 68 {
        return Err(DicomError::TooShort);
    }
    let protocol_version = u16::from_be_bytes([body[0], body[1]]);
    let mut called_ae = [0u8; 16];
    called_ae.copy_from_slice(&body[4..20]);
    let mut calling_ae = [0u8; 16];
    calling_ae.copy_from_slice(&body[20..36]);
    // body[36..68] is reserved (must be zero per PS3.8, not enforced).

    let mut pres_contexts: Vec<ParsedPresContext> = Vec::new();
    let mut max_pdu_length = 0u32;
    let mut roles: Vec<RoleSelection> = Vec::new();
    let mut pos = 68usize;
    while pos < body.len() {
        if body.len() - pos < 4 {
            return Err(DicomError::TooShort);
        }
        let item_type = body[pos];
        let item_len = u16::from_be_bytes([body[pos + 2], body[pos + 3]]) as usize;
        let item_start = pos + 4;
        let item_end = item_start
            .checked_add(item_len)
            .ok_or(DicomError::Oversize)?;
        if item_end > body.len() {
            return Err(DicomError::Truncated);
        }
        let item = &body[item_start..item_end];
        match item_type {
            // 0x10 Application Context — presence is all we consume; the
            // only registered name is 1.2.840.10008.3.1.1.1 and this SCP
            // speaks no other application context.
            0x10 => {}
            // 0x20 Presentation Context (RQ form).
            0x20 => {
                if pres_contexts.len() >= MAX_PARSED_PRES_CONTEXTS {
                    return Err(DicomError::Oversize);
                }
                pres_contexts.push(parse_pres_context_rq(item)?);
            }
            // 0x50 User Information — scan sub-items for 0x51 Maximum Length.
            0x50 => {
                let mut sp = 0usize;
                while sp < item.len() {
                    if item.len() - sp < 4 {
                        return Err(DicomError::TooShort);
                    }
                    let sub_type = item[sp];
                    let sub_len = u16::from_be_bytes([item[sp + 2], item[sp + 3]]) as usize;
                    let sub_start = sp + 4;
                    let sub_end = sub_start.checked_add(sub_len).ok_or(DicomError::Oversize)?;
                    if sub_end > item.len() {
                        return Err(DicomError::Truncated);
                    }
                    if sub_type == 0x51 && sub_len == 4 {
                        max_pdu_length = u32::from_be_bytes([
                            item[sub_start],
                            item[sub_start + 1],
                            item[sub_start + 2],
                            item[sub_start + 3],
                        ]);
                    }
                    if sub_type == 0x54 {
                        if let Some(r) = parse_role(&item[sub_start..sub_end])? {
                            // One per class, so at most STORAGE_CLASSES long.
                            if !roles.iter().any(|have| have.class == r.class) {
                                roles.push(r);
                            }
                        }
                    }
                    sp = sub_end;
                }
            }
            // Unknown / not-yet-registered item types: skip (PS3.8 §9.3.2
            // reserves the range; strict rejection would break forward
            // compatibility with newer DICOM editions).
            _ => {}
        }
        pos = item_end;
    }
    if pres_contexts.is_empty() {
        return Err(DicomError::Malformed);
    }
    Ok(AssociateRq {
        protocol_version,
        called_ae,
        calling_ae,
        pres_contexts,
        max_pdu_length,
        roles,
    })
}

/// Parse one Presentation Context item (RQ form): id(1) + reserved(3) +
/// abstract-syntax (0x30) and transfer-syntax (0x40) sub-items.
fn parse_pres_context_rq(item: &[u8]) -> Result<ParsedPresContext, DicomError> {
    if item.len() < 4 {
        return Err(DicomError::TooShort);
    }
    let id = item[0];
    let mut abstract_syntax = String::new();
    let mut transfer_syntaxes: Vec<String> = Vec::new();
    let mut pos = 4usize;
    while pos < item.len() {
        if item.len() - pos < 4 {
            return Err(DicomError::TooShort);
        }
        let sub_type = item[pos];
        let sub_len = u16::from_be_bytes([item[pos + 2], item[pos + 3]]) as usize;
        let sub_start = pos + 4;
        let sub_end = sub_start.checked_add(sub_len).ok_or(DicomError::Oversize)?;
        if sub_end > item.len() {
            return Err(DicomError::Truncated);
        }
        let sub = &item[sub_start..sub_end];
        match sub_type {
            0x30 => abstract_syntax = parse_uid(sub)?,
            0x40 => {
                if transfer_syntaxes.len() < MAX_PARSED_TRANSFER_SYNTAXES {
                    transfer_syntaxes.push(parse_uid(sub)?);
                }
            }
            _ => {}
        }
        pos = sub_end;
    }
    if abstract_syntax.is_empty() || transfer_syntaxes.is_empty() {
        return Err(DicomError::Malformed);
    }
    Ok(ParsedPresContext {
        id,
        abstract_syntax,
        transfer_syntaxes,
    })
}

/// Parse a UID item value: strip trailing NUL/space padding (PS3.5 UI values
/// are NUL-padded to even length), enforce the 64-byte UID limit and the
/// [0-9.] charset so the result is safe for filenames and logs.
fn parse_uid(raw: &[u8]) -> Result<String, DicomError> {
    let mut end = raw.len();
    while end > 0 && (raw[end - 1] == 0x00 || raw[end - 1] == b' ') {
        end -= 1;
    }
    let s = &raw[..end];
    if s.is_empty() {
        return Err(DicomError::Malformed);
    }
    if s.len() > MAX_UID_LEN {
        return Err(DicomError::UidTooLong);
    }
    if !s.iter().all(|&c| c.is_ascii_digit() || c == b'.') {
        return Err(DicomError::Malformed);
    }
    core::str::from_utf8(s)
        .map(String::from)
        .map_err(|_| DicomError::Malformed)
}

// ─── SCP-side: presentation-context negotiation policy ──────────────────────
//
// ACCEPT: the STORAGE_CLASSES with any of STORAGE_SYNTAXES; Verification,
// Study Root FIND / GET and Modality Worklist FIND, each
// ONLY with Implicit VR Little Endian — the one transfer syntax the DIMSE
// reassembler and the raw-dataset store are written for (see dicom_scp.rs
// header for the scope rationale).  Everything else is rejected per-context:
//   result 3 = abstract-syntax-not-supported
//   result 4 = transfer-syntaxes-not-supported
// (PS3.8 Table 9-18; the association itself still comes up so the SCU sees
// the per-context verdicts instead of a bare TCP drop.)

/// Presentation context result: acceptance.
pub const PC_ACCEPTANCE: u8 = 0;
/// Presentation context result: user-rejection (not emitted by this SCP).
pub const PC_USER_REJECTION: u8 = 1;
/// Presentation context result: no-reason/provider rejection.
pub const PC_NO_REASON: u8 = 2;
/// Presentation context result: abstract-syntax-not-supported.
pub const PC_ABSTRACT_SYNTAX_NOT_SUPPORTED: u8 = 3;
/// Presentation context result: transfer-syntaxes-not-supported.
pub const PC_TRANSFER_SYNTAXES_NOT_SUPPORTED: u8 = 4;

/// Apply the SCP acceptance policy to one proposed presentation context.
///
/// Returns `(result, accepted_transfer_syntax)`; `Some(..)` only when
/// `result == PC_ACCEPTANCE`.
pub fn negotiate_pres_context(pc: &ParsedPresContext) -> (u8, Option<&'static str>) {
    // MOVE stays rejected: see the dicom_scp.rs header.
    let storage = storage_class_index(&pc.abstract_syntax).is_some();
    if !storage
        && pc.abstract_syntax != SOP_VERIFICATION
        && pc.abstract_syntax != SOP_STUDY_ROOT_GET
        && pc.abstract_syntax != SOP_STUDY_ROOT_FIND
        && pc.abstract_syntax != SOP_MODALITY_WORKLIST_FIND
        && pc.abstract_syntax != SOP_MPPS
    {
        return (PC_ABSTRACT_SYNTAX_NOT_SUPPORTED, None);
    }
    // Queries, retrieves, exam reports and C-ECHO take Implicit VR alone: the identifier
    // parser and encoder are Implicit VR.
    let supported: &[&'static str] = if storage {
        &STORAGE_SYNTAXES
    } else {
        &STORAGE_SYNTAXES[..1]
    };
    for ours in supported {
        if pc.transfer_syntaxes.iter().any(|ts| ts == ours) {
            return (PC_ACCEPTANCE, Some(ours));
        }
    }
    (PC_TRANSFER_SYNTAXES_NOT_SUPPORTED, None)
}

// ─── SCP-side: A-ASSOCIATE-AC / RJ / ABORT builders ─────────────────────────

/// Per-context verdict to encode into an A-ASSOCIATE-AC.
pub struct PresContextReply<'a> {
    /// Presentation context ID echoed from the RQ.
    pub id: u8,
    /// Result/reason byte (PC_* constants).
    pub result: u8,
    /// Transfer syntax sub-item value.  For acceptances this is the
    /// negotiated syntax; for rejections the peer's first proposal is echoed
    /// because PS3.8 §9.3.3.2 still requires the sub-item to be present.
    pub transfer_syntax: &'a str,
}

/// Build an A-ASSOCIATE-AC PDU (PS3.8 §9.3.3).
///
/// `called_ae`/`calling_ae` are echoed verbatim from the RQ fixed header.
/// `max_pdu_length` is OUR receive ceiling, echoed in the user-information
/// item (0x51) exactly as the RQ builder does.
pub fn build_associate_ac(
    called_ae: &[u8; 16],
    calling_ae: &[u8; 16],
    contexts: &[PresContextReply<'_>],
    max_pdu_length: u32,
) -> Result<Vec<u8>, DicomError> {
    build_associate_ac_ident(called_ae, calling_ae, contexts, max_pdu_length, "", "", &[])
}

/// `build_associate_ac` plus the implementation identification sub-items
/// (2026-12-12): Implementation Class UID (0x52) and Implementation Version
/// Name (0x55) in the user-information item.  PS3.7 §D.3.3.2 makes the
/// class UID mandatory in the AC; the listener had none to send before it
/// had a Part 10 writer.  An empty string leaves the sub-item out (the
/// plain builder, kept for its callers and the fuzz corpus).  `roles` are the
/// role selections accepted (0x54), as the peer proposed them.
pub fn build_associate_ac_ident(
    called_ae: &[u8; 16],
    calling_ae: &[u8; 16],
    contexts: &[PresContextReply<'_>],
    max_pdu_length: u32,
    impl_class_uid: &str,
    impl_version_name: &str,
    roles: &[RoleSelection],
) -> Result<Vec<u8>, DicomError> {
    if impl_class_uid.len() > MAX_UID_LEN || impl_version_name.len() > 16 {
        return Err(DicomError::UidTooLong);
    }
    let mut variable: Vec<u8> = Vec::new();

    // ── Application Context (item type 0x10) ─────────────────────────────────
    write_item(&mut variable, 0x10, b"1.2.840.10008.3.1.1.1")?;

    // ── Presentation Context items (AC form, type 0x21) ──────────────────────
    for pc in contexts {
        let mut pc_body: Vec<u8> = Vec::new();
        pc_body.push(pc.id);
        pc_body.push(0x00); // reserved
        pc_body.push(pc.result);
        pc_body.push(0x00); // reserved
        let ts = pc.transfer_syntax.as_bytes();
        if ts.len() > 64 {
            return Err(DicomError::UidTooLong);
        }
        write_item(&mut pc_body, 0x40, ts)?;
        write_item(&mut variable, 0x21, &pc_body)?;
    }

    // ── User Information (0x50) with our Maximum PDU Length (0x51) ───────────
    let mut user_info: Vec<u8> = Vec::new();
    write_max_pdu_sub_item(&mut user_info, max_pdu_length);
    if !impl_class_uid.is_empty() {
        write_item(&mut user_info, 0x52, impl_class_uid.as_bytes())?;
    }
    for r in roles {
        let Some(uid) = STORAGE_CLASSES.get(r.class) else {
            continue;
        };
        let mut sub: Vec<u8> = Vec::new();
        sub.push(0);
        sub.push(uid.len() as u8); // table entries are at most 64 long
        sub.extend_from_slice(uid.as_bytes());
        sub.push(u8::from(r.scu));
        sub.push(u8::from(r.scp));
        write_item(&mut user_info, 0x54, &sub)?;
    }
    if !impl_version_name.is_empty() {
        write_item(&mut user_info, 0x55, impl_version_name.as_bytes())?;
    }
    write_item(&mut variable, 0x50, &user_info)?;

    // ── Fixed header, identical layout to the RQ ────────────────────────────
    let mut fixed: Vec<u8> = Vec::new();
    fixed
        .try_reserve_exact(68)
        .map_err(|_| DicomError::Oversize)?;
    fixed.extend_from_slice(&[0x00, 0x01]); // protocol version = 1
    fixed.extend_from_slice(&[0x00, 0x00]); // reserved
    fixed.extend_from_slice(called_ae);
    fixed.extend_from_slice(calling_ae);
    fixed.extend_from_slice(&[0u8; 32]); // reserved

    let body_len_usize = fixed.len() + variable.len();
    if body_len_usize > MAX_PDU_LEN || body_len_usize > u32::MAX as usize {
        return Err(DicomError::Oversize);
    }
    let total = 6usize
        .checked_add(body_len_usize)
        .ok_or(DicomError::Oversize)?;
    let mut out: Vec<u8> = Vec::new();
    out.try_reserve_exact(total)
        .map_err(|_| DicomError::Oversize)?;
    out.push(PDU_A_ASSOCIATE_AC);
    out.push(0x00); // reserved
    push_u32(&mut out, body_len_usize as u32);
    out.extend_from_slice(&fixed);
    out.extend_from_slice(&variable);
    Ok(out)
}

// A-ASSOCIATE-RJ fields (PS3.8 §9.3.4).
/// A-ASSOCIATE-RJ result: rejected-permanent.
pub const RJ_REJECTED_PERMANENT: u8 = 1;
/// A-ASSOCIATE-RJ source: DICOM UL service-provider (ACSE related).
pub const RJ_SOURCE_SERVICE_PROVIDER_ACSE: u8 = 2;
/// A-ASSOCIATE-RJ reason (provider/ACSE): no-reason-given.
pub const RJ_REASON_NO_REASON_GIVEN: u8 = 1;
/// A-ASSOCIATE-RJ reason (provider/ACSE): protocol-version-not-supported.
pub const RJ_REASON_PROTOCOL_VERSION_NOT_SUPPORTED: u8 = 2;

/// Build an A-ASSOCIATE-RJ PDU: permanent rejection, source =
/// service-provider (ACSE).  Emitted when the RQ is unparseable or speaks an
/// unsupported protocol version — SOP-class policy failures are reported
/// per-context inside the AC instead.
pub fn build_associate_rj(reason: u8) -> Vec<u8> {
    let mut out = Vec::with_capacity(10);
    out.push(PDU_A_ASSOCIATE_RJ);
    out.push(0x00); // reserved
    push_u32(&mut out, 4); // length = 4
    out.push(0x00); // reserved
    out.push(RJ_REJECTED_PERMANENT);
    out.push(RJ_SOURCE_SERVICE_PROVIDER_ACSE);
    out.push(reason);
    out
}

// A-ABORT fields (PS3.8 §9.3.8).
/// A-ABORT source: DICOM UL service-user.
pub const ABORT_SOURCE_SERVICE_USER: u8 = 0;
/// A-ABORT source: DICOM UL service-provider.
pub const ABORT_SOURCE_SERVICE_PROVIDER: u8 = 2;
/// A-ABORT reason (provider): reason-not-specified.
pub const ABORT_REASON_NOT_SPECIFIED: u8 = 0;
/// A-ABORT reason (provider): unrecognized-PDU.
pub const ABORT_REASON_UNRECOGNIZED_PDU: u8 = 1;
/// A-ABORT reason (provider): unexpected-PDU.
pub const ABORT_REASON_UNEXPECTED_PDU: u8 = 2;
/// A-ABORT reason (provider): invalid-PDU-parameter-value.
pub const ABORT_REASON_INVALID_PDU_PARAMETER: u8 = 6;

/// Build an A-ABORT PDU (PS3.8 §9.3.8).
pub fn build_abort(source: u8, reason: u8) -> Vec<u8> {
    let mut out = Vec::with_capacity(10);
    out.push(PDU_A_ABORT);
    out.push(0x00); // reserved
    push_u32(&mut out, 4); // length = 4
    out.push(0x00); // reserved
    out.push(0x00); // reserved
    out.push(source);
    out.push(reason);
    out
}

// ─── SCP-side: DIMSE command-set parser (Implicit VR Little Endian) ─────────
//
// Command elements are group 0x0000 only, encoded tag(4 LE) + length(4 LE) +
// value (PS3.7 §9.3, PS3.5 §7.1 Implicit VR).  The parser is deliberately
// narrow: it extracts the fields the SCP needs and ignores the rest
// (priority, move destination, …); unknown group-0x0000 elements are skipped,
// any non-0x0000 group is Malformed (command sets never carry data groups).

/// DIMSE command field: C-STORE-RQ.
pub const CMD_C_STORE_RQ: u16 = 0x0001;
/// DIMSE command field: C-STORE-RSP.
pub const CMD_C_STORE_RSP: u16 = 0x8001;
/// DIMSE command field: C-ECHO-RQ.
pub const CMD_C_ECHO_RQ: u16 = 0x0030;
/// DIMSE command field: C-ECHO-RSP.
pub const CMD_C_ECHO_RSP: u16 = 0x8030;
/// DIMSE command field: C-FIND-RQ.
pub const CMD_C_FIND_RQ: u16 = 0x0020;
/// DIMSE command field: C-FIND-RSP.
pub const CMD_C_FIND_RSP: u16 = 0x8020;
/// DIMSE command field: C-GET-RQ.
pub const CMD_C_GET_RQ: u16 = 0x0010;
/// DIMSE command field: C-GET-RSP.
pub const CMD_C_GET_RSP: u16 = 0x8010;
/// DIMSE command field: C-CANCEL-RQ (PS3.7 §9.3.2.3) — ends a C-FIND or C-GET.
pub const CMD_C_CANCEL_RQ: u16 = 0x0FFF;
/// N-CREATE-RQ (PS3.7 §10.3.5); the response has bit 15 set.
pub const CMD_N_CREATE_RQ: u16 = 0x0140;
/// N-SET-RQ (PS3.7 §10.3.3); the response has bit 15 set.
pub const CMD_N_SET_RQ: u16 = 0x0120;

/// DIMSE status: success (PS3.7 Annex C).
pub const STATUS_SUCCESS: u16 = 0x0000;
/// DIMSE status: processing failure.
pub const STATUS_PROCESSING_FAILURE: u16 = 0x0110;
/// DIMSE status: failure — duplicate SOP instance (PS3.4 / PS3.7 0111H).
/// Sent when a C-STORE carries a SOP Instance UID already stored with
/// DIFFERENT bytes: a stored original is never overwritten (source-image
/// integrity, 2026-12-10).
pub const STATUS_DUPLICATE_SOP_INSTANCE: u16 = 0x0111;
/// DIMSE status: refused — out of resources (emitted on dataset-cap overflow).
pub const STATUS_REFUSED_OUT_OF_RESOURCES: u16 = 0xA700;
/// DIMSE status: error — data set does not match SOP class (also used for
/// storage-layer write failures; the failure CLASS is what the SCU needs).
pub const STATUS_ERROR_DATASET_MISMATCH: u16 = 0xA900;

/// What C-STORE does with a data set whose SOP Instance UID may already be
/// stored (source-image integrity, 2026-12-10).  Before this the store was
/// last-write-wins, so a second C-STORE with the same UID silently replaced
/// the original image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreDecision {
    /// Nothing stored under this UID: write it.
    Write,
    /// The same bytes are already stored (an SCU retry): success, no write.
    AlreadyStored,
    /// Different bytes under the same UID: refuse with
    /// `STATUS_DUPLICATE_SOP_INSTANCE`, keep the original.
    Duplicate,
}

/// `existing` = the bytes stored under the UID, or `None` when there are
/// none.  An existing object that could not be read must be passed as
/// `Some(&[])`-like mismatching bytes by the caller: unknown means keep it.
#[must_use]
pub fn store_decision(existing: Option<&[u8]>, new: &[u8]) -> StoreDecision {
    match existing {
        None => StoreDecision::Write,
        Some(old) if old == new => StoreDecision::AlreadyStored,
        Some(_) => StoreDecision::Duplicate,
    }
}

/// Parsed DIMSE command set (fields relevant to C-ECHO/C-STORE handling).
#[derive(Debug)]
pub struct DimseCommand {
    /// (0000,0000) Command Group Length (0 when absent).
    pub command_group_length: u32,
    /// (0000,0100) Command Field — CMD_* constant.
    pub command_field: u16,
    /// (0000,0110) Message ID.
    pub message_id: u16,
    /// (0000,0002) Affected SOP Class UID; (0000,0003) Requested SOP Class
    /// UID is folded into the same field (never both in one command set).
    /// Empty when absent.
    pub affected_sop_class_uid: String,
    /// (0000,1000) Affected SOP Instance UID (C-STORE-RQ, N-CREATE-RQ) or
    /// (0000,1001) Requested SOP Instance UID (N-SET-RQ).  Empty when absent.
    pub affected_sop_instance_uid: String,
    /// (0000,0800) Command Data Set Type: 0x0101 = no data set follows.
    /// Defaults to 0x0101 when the element is absent.
    pub command_data_set_type: u16,
    /// (0000,0120) Message ID Being Responded To (responses only, else 0).
    pub responded_to: u16,
    /// (0000,0900) Status (responses only).  `None` when absent: a response
    /// without one must not read as Success.
    pub status: Option<u16>,
}

/// Parse a complete DIMSE command set (Implicit VR Little Endian).
///
/// `cmd` is the reassembled command byte stream (all PDV command fragments
/// concatenated).  All lengths are bounds-checked; UID values go through
/// `parse_uid` (charset-validated, ≤ 64 B) so downstream consumers (audit
/// hash, filename) never see arbitrary bytes.
pub fn parse_dimse_command(cmd: &[u8]) -> Result<DimseCommand, DicomError> {
    let mut out = DimseCommand {
        command_group_length: 0,
        command_field: 0,
        message_id: 0,
        affected_sop_class_uid: String::new(),
        affected_sop_instance_uid: String::new(),
        command_data_set_type: 0x0101,
        responded_to: 0,
        status: None,
    };
    let mut pos = 0usize;
    while pos < cmd.len() {
        if cmd.len() - pos < 8 {
            return Err(DicomError::TooShort);
        }
        let group = u16::from_le_bytes([cmd[pos], cmd[pos + 1]]);
        let elem = u16::from_le_bytes([cmd[pos + 2], cmd[pos + 3]]);
        let vlen =
            u32::from_le_bytes([cmd[pos + 4], cmd[pos + 5], cmd[pos + 6], cmd[pos + 7]]) as usize;
        let vstart = pos + 8;
        let vend = vstart.checked_add(vlen).ok_or(DicomError::Oversize)?;
        if vend > cmd.len() {
            return Err(DicomError::Truncated);
        }
        let val = &cmd[vstart..vend];
        if group != 0x0000 {
            return Err(DicomError::Malformed);
        }
        match elem {
            0x0000 => out.command_group_length = read_dimse_ul(val)?,
            0x0100 => out.command_field = read_dimse_us(val)?,
            0x0110 => out.message_id = read_dimse_us(val)?,
            0x0120 => out.responded_to = read_dimse_us(val)?,
            0x0900 => out.status = Some(read_dimse_us(val)?),
            0x0002 | 0x0003 => out.affected_sop_class_uid = parse_uid(val)?,
            0x0800 => out.command_data_set_type = read_dimse_us(val)?,
            0x1000 | 0x1001 => out.affected_sop_instance_uid = parse_uid(val)?,
            _ => {}
        }
        pos = vend;
    }
    Ok(out)
}

fn read_dimse_us(val: &[u8]) -> Result<u16, DicomError> {
    if val.len() != 2 {
        return Err(DicomError::Malformed);
    }
    Ok(u16::from_le_bytes([val[0], val[1]]))
}

fn read_dimse_ul(val: &[u8]) -> Result<u32, DicomError> {
    if val.len() != 4 {
        return Err(DicomError::Malformed);
    }
    Ok(u32::from_le_bytes([val[0], val[1], val[2], val[3]]))
}

// ─── SCP-side: DIMSE response builders ──────────────────────────────────────

/// Build a C-ECHO-RSP DIMSE command set with status Success (PS3.7 §9.3.5).
pub fn build_cecho_rsp(message_id: u16) -> Vec<u8> {
    let mut ds = Vec::new();
    // (0000,0002) AffectedSOPClassUID = Verification
    write_dimse_ui(&mut ds, 0x0000, 0x0002, SOP_VERIFICATION);
    // (0000,0100) CommandField = 0x8030 (C-ECHO-RSP)
    write_dimse_us(&mut ds, 0x0000, 0x0100, CMD_C_ECHO_RSP);
    // (0000,0120) MessageIDBeingRespondedTo
    write_dimse_us(&mut ds, 0x0000, 0x0120, message_id);
    // (0000,0800) CommandDataSetType = 0x0101 (no dataset)
    write_dimse_us(&mut ds, 0x0000, 0x0800, 0x0101);
    // (0000,0900) Status = 0x0000 (Success)
    write_dimse_us(&mut ds, 0x0000, 0x0900, STATUS_SUCCESS);
    prepend_group_length(&mut ds);
    ds
}

/// Build a C-STORE-RSP DIMSE command set (PS3.7 §9.3.1).
///
/// `status` is a STATUS_* constant: 0x0000 on success, 0xA700 when the data
/// set exceeded the storage cap, 0xA900 on SOP-class mismatch or a
/// storage-layer write failure.
pub fn build_cstore_rsp(
    message_id: u16,
    sop_class_uid: &str,
    sop_instance_uid: &str,
    status: u16,
) -> Vec<u8> {
    let mut ds = Vec::new();
    // (0000,0002) AffectedSOPClassUID
    write_dimse_ui(&mut ds, 0x0000, 0x0002, sop_class_uid);
    // (0000,0100) CommandField = 0x8001 (C-STORE-RSP)
    write_dimse_us(&mut ds, 0x0000, 0x0100, CMD_C_STORE_RSP);
    // (0000,0120) MessageIDBeingRespondedTo
    write_dimse_us(&mut ds, 0x0000, 0x0120, message_id);
    // (0000,0800) CommandDataSetType = 0x0101 (no dataset)
    write_dimse_us(&mut ds, 0x0000, 0x0800, 0x0101);
    // (0000,0900) Status
    write_dimse_us(&mut ds, 0x0000, 0x0900, status);
    // (0000,1000) AffectedSOPInstanceUID
    write_dimse_ui(&mut ds, 0x0000, 0x1000, sop_instance_uid);
    prepend_group_length(&mut ds);
    ds
}

/// Build the response to an N-CREATE-RQ or N-SET-RQ (`request` = its
/// Command Field) without a data set (PS3.7 §10.3.3.2, §10.3.5.2).
/// `error_comment`: static text only, as in [`build_cfind_rsp`].
pub fn build_n_rsp(
    request: u16,
    message_id: u16,
    sop_class_uid: &str,
    sop_instance_uid: &str,
    status: u16,
    error_id: Option<u16>,
    error_comment: &str,
) -> Vec<u8> {
    let mut ds = Vec::new();
    write_dimse_ui(&mut ds, 0x0000, 0x0002, sop_class_uid);
    write_dimse_us(&mut ds, 0x0000, 0x0100, request | 0x8000);
    write_dimse_us(&mut ds, 0x0000, 0x0120, message_id);
    write_dimse_us(&mut ds, 0x0000, 0x0800, 0x0101);
    write_dimse_us(&mut ds, 0x0000, 0x0900, status);
    if !error_comment.is_empty() && error_comment.len() <= 64 {
        write_dimse_lo(&mut ds, 0x0000, 0x0902, error_comment);
    }
    if let Some(id) = error_id {
        write_dimse_us(&mut ds, 0x0000, 0x0903, id);
    }
    if !sop_instance_uid.is_empty() {
        write_dimse_ui(&mut ds, 0x0000, 0x1000, sop_instance_uid);
    }
    prepend_group_length(&mut ds);
    ds
}

/// Build a C-FIND-RSP DIMSE command set (PS3.7 §9.3.2.2).
///
/// `has_identifier` is true for a Pending response (an identifier data set
/// follows on the same presentation context) and false for the final one.
/// `error_comment` goes into (0000,0902) when not empty: a STATIC,
/// content-free reason (≤ 64 chars) so an integrator can tell why a query
/// was refused — never text derived from the identifier, which is PHI.
pub fn build_cfind_rsp(
    message_id: u16,
    sop_class_uid: &str,
    status: u16,
    has_identifier: bool,
    error_comment: &str,
) -> Vec<u8> {
    let mut ds = Vec::new();
    // (0000,0002) AffectedSOPClassUID
    write_dimse_ui(&mut ds, 0x0000, 0x0002, sop_class_uid);
    // (0000,0100) CommandField = 0x8020 (C-FIND-RSP)
    write_dimse_us(&mut ds, 0x0000, 0x0100, CMD_C_FIND_RSP);
    // (0000,0120) MessageIDBeingRespondedTo
    write_dimse_us(&mut ds, 0x0000, 0x0120, message_id);
    // (0000,0800) CommandDataSetType: 0x0101 = none, anything else = present
    write_dimse_us(
        &mut ds,
        0x0000,
        0x0800,
        if has_identifier { 0x0001 } else { 0x0101 },
    );
    // (0000,0900) Status
    write_dimse_us(&mut ds, 0x0000, 0x0900, status);
    if !error_comment.is_empty() && error_comment.len() <= 64 {
        // (0000,0902) ErrorComment
        write_dimse_lo(&mut ds, 0x0000, 0x0902, error_comment);
    }
    prepend_group_length(&mut ds);
    ds
}

/// Sub-operation counts of a C-GET (PS3.4 §C.4.3.1.4).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SubOps {
    pub remaining: u16,
    pub completed: u16,
    pub failed: u16,
    pub warning: u16,
}

/// Build a C-GET-RSP command set (PS3.7 §9.3.3.2).  Number of Remaining
/// Sub-operations is sent only while Pending or on Cancel, as the standard
/// has it.  `has_identifier`: a Failed SOP Instance UID List follows.
pub fn build_cget_rsp(
    message_id: u16,
    status: u16,
    ops: SubOps,
    has_identifier: bool,
    error_comment: &str,
) -> Vec<u8> {
    let mut ds = Vec::new();
    write_dimse_ui(&mut ds, 0x0000, 0x0002, SOP_STUDY_ROOT_GET);
    write_dimse_us(&mut ds, 0x0000, 0x0100, CMD_C_GET_RSP);
    write_dimse_us(&mut ds, 0x0000, 0x0120, message_id);
    write_dimse_us(
        &mut ds,
        0x0000,
        0x0800,
        if has_identifier { 0x0001 } else { 0x0101 },
    );
    write_dimse_us(&mut ds, 0x0000, 0x0900, status);
    if !error_comment.is_empty() && error_comment.len() <= 64 {
        write_dimse_lo(&mut ds, 0x0000, 0x0902, error_comment);
    }
    if status == 0xFF00 || status == 0xFE00 {
        write_dimse_us(&mut ds, 0x0000, 0x1020, ops.remaining);
    }
    write_dimse_us(&mut ds, 0x0000, 0x1021, ops.completed);
    write_dimse_us(&mut ds, 0x0000, 0x1022, ops.failed);
    write_dimse_us(&mut ds, 0x0000, 0x1023, ops.warning);
    prepend_group_length(&mut ds);
    ds
}

/// Smallest peer maximum-PDU length honoured when fragmenting; a peer that
/// advertises less gets PDUs of this size (it could not have sent its own
/// A-ASSOCIATE-RQ in less).
pub const MIN_PEER_PDU_LEN: u32 = 256;

/// Wrap one DIMSE command set or data set in as many P-DATA-TF PDUs as the
/// PEER's maximum PDU length needs (PS3.8 §9.3.5: one PDV per PDU here, the
/// last carries the last-fragment bit).
///
/// `peer_max_pdu` is the 0x51 value from the peer's A-ASSOCIATE-RQ (0 =
/// no limit stated); `own_cap` bounds it from our side so one PDU always
/// fits the TLS transmit buffer.  The C-ECHO / C-STORE responses are far
/// below any limit and keep using `build_pdata`; C-FIND identifiers are the
/// first payload that can exceed a small peer limit.
pub fn build_pdata_stream(
    pres_context_id: u8,
    is_command: bool,
    payload: &[u8],
    peer_max_pdu: u32,
    own_cap: u32,
) -> Result<Vec<u8>, DicomError> {
    build_pdata_part(
        pres_context_id,
        is_command,
        payload,
        true,
        peer_max_pdu,
        own_cap,
    )
}

/// [`build_pdata_stream`] for one part of a payload sent in several; only
/// the part with `ends` carries the last-fragment bit.
pub fn build_pdata_part(
    pres_context_id: u8,
    is_command: bool,
    payload: &[u8],
    ends: bool,
    peer_max_pdu: u32,
    own_cap: u32,
) -> Result<Vec<u8>, DicomError> {
    let mut limit = if peer_max_pdu == 0 {
        own_cap
    } else {
        peer_max_pdu.min(own_cap)
    };
    if limit < MIN_PEER_PDU_LEN {
        limit = MIN_PEER_PDU_LEN;
    }
    // PDU body = PDV length(4) + context(1) + control(1) + fragment.
    let frag = (limit as usize).saturating_sub(6).max(1);
    let mut out: Vec<u8> = Vec::new();
    let pdus = payload.len() / frag + 1;
    out.try_reserve_exact(payload.len() + pdus * 12)
        .map_err(|_| DicomError::Oversize)?;
    let mut rest = payload;
    loop {
        let n = rest.len().min(frag);
        let (head, tail) = rest.split_at(n);
        let pdu = build_pdata(pres_context_id, is_command, ends && tail.is_empty(), head)?;
        out.extend_from_slice(&pdu);
        rest = tail;
        if rest.is_empty() {
            break;
        }
    }
    Ok(out)
}

// ─── Private helpers ─────────────────────────────────────────────────────────

/// Write a DICOM sub-item: `item_type (1) + reserved (1) + length (2) + data`.
///
/// The DICOM sub-item length field is u16, so `data.len()` must fit in 65 535
/// bytes.  Silent truncation here would corrupt the wire format and let an
/// attacker confuse parsers.
fn write_item(out: &mut Vec<u8>, item_type: u8, data: &[u8]) -> Result<(), DicomError> {
    if data.len() > u16::MAX as usize {
        return Err(DicomError::Oversize);
    }
    let len = data.len() as u16;
    out.push(item_type);
    out.push(0x00);
    out.push((len >> 8) as u8);
    out.push((len & 0xFF) as u8);
    out.extend_from_slice(data);
    Ok(())
}

fn push_u32(out: &mut Vec<u8>, v: u32) {
    out.push(((v >> 24) & 0xFF) as u8);
    out.push(((v >> 16) & 0xFF) as u8);
    out.push(((v >> 8) & 0xFF) as u8);
    out.push((v & 0xFF) as u8);
}

/// Append a Maximum-Length-Received sub-item (0x51, PS3.8 §D.1.1) to a
/// user-information item body: type(1) + reserved(1) + length(2)=4 + u32 BE.
fn write_max_pdu_sub_item(out: &mut Vec<u8>, max_pdu: u32) {
    out.push(0x51); // Maximum-length-received sub-item type
    out.push(0x00); // reserved
    out.push(0x00);
    out.push(0x04); // item length = 4
    push_u32(out, max_pdu);
}

fn push_u16_le(out: &mut Vec<u8>, v: u16) {
    out.push((v & 0xFF) as u8);
    out.push((v >> 8) as u8);
}

fn push_u32_le(out: &mut Vec<u8>, v: u32) {
    out.push((v & 0xFF) as u8);
    out.push(((v >> 8) & 0xFF) as u8);
    out.push(((v >> 16) & 0xFF) as u8);
    out.push(((v >> 24) & 0xFF) as u8);
}

/// Write a DIMSE attribute with implicit VR LE encoding: tag (group|elem LE) + length (4 LE) + value.
fn write_dimse_attr(out: &mut Vec<u8>, group: u16, elem: u16, value: &[u8]) {
    push_u16_le(out, group);
    push_u16_le(out, elem);
    // Implicit VR: 4-byte little-endian length
    let len = value.len() as u32;
    push_u32_le(out, len);
    out.extend_from_slice(value);
}

/// Write a UI (UID) attribute, padded to even length with null byte.
fn write_dimse_ui(out: &mut Vec<u8>, group: u16, elem: u16, uid: &str) {
    let b = uid.as_bytes();
    if b.len() % 2 == 0 {
        write_dimse_attr(out, group, elem, b);
    } else {
        // Builder-controlled input; size is bounded (UIDs ≤ 64 bytes per
        // DICOM PS3.5).  Use `try_reserve_exact` for consistency with the
        // attacker-influenced sites; on the (impossible) failure path we
        // simply fall back to push-on-demand growth.
        let mut padded: Vec<u8> = Vec::new();
        let _ = padded.try_reserve_exact(b.len() + 1);
        padded.extend_from_slice(b);
        padded.push(0x00); // null pad for even length
        write_dimse_attr(out, group, elem, &padded);
    }
}

/// Write a US (unsigned short) attribute (2 bytes LE).
fn write_dimse_us(out: &mut Vec<u8>, group: u16, elem: u16, value: u16) {
    let v = [(value & 0xFF) as u8, (value >> 8) as u8];
    write_dimse_attr(out, group, elem, &v);
}

/// Write a CS (code string) attribute, space-padded to even length.
fn write_dimse_cs(out: &mut Vec<u8>, group: u16, elem: u16, value: &str) {
    let b = value.as_bytes();
    if b.len() % 2 == 0 {
        write_dimse_attr(out, group, elem, b);
    } else {
        let mut padded: Vec<u8> = Vec::new();
        let _ = padded.try_reserve_exact(b.len() + 1);
        padded.extend_from_slice(b);
        padded.push(b' '); // space-pad for even length
        write_dimse_attr(out, group, elem, &padded);
    }
}

/// Write an LO (long string) attribute.
fn write_dimse_lo(out: &mut Vec<u8>, group: u16, elem: u16, value: &str) {
    write_dimse_cs(out, group, elem, value); // same padding rules
}

/// Prepend the Command Group Length attribute (0000,0000) with the total byte
/// count of all subsequent attributes already written to `ds`.
fn prepend_group_length(ds: &mut Vec<u8>) {
    let total_len = ds.len() as u32;
    // (0000,0000) UL value = total_len
    let mut prefix: Vec<u8> = Vec::new();
    let _ = prefix.try_reserve_exact(12);
    push_u16_le(&mut prefix, 0x0000); // group
    push_u16_le(&mut prefix, 0x0000); // elem
    push_u32_le(&mut prefix, 4u32); // length of UL value
    push_u32_le(&mut prefix, total_len);
    // Prepend: insert at front
    let mut new_ds = prefix;
    new_ds.extend_from_slice(ds);
    *ds = new_ds;
}

// ─── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pad_ae_title_ok() {
        let t = pad_ae_title("NEXUSAI").unwrap();
        assert_eq!(t[0..7], *b"NEXUSAI");
        assert_eq!(t[7..16], *b"         ");
    }

    #[test]
    fn pad_ae_title_too_long() {
        assert_eq!(
            pad_ae_title("AEEEEEEEEEEEEEEEEE"),
            Err(DicomError::AeTitleTooLong)
        );
    }

    #[test]
    fn associate_rq_builds() {
        let pc = PresContextProposal {
            id: 1,
            abstract_syntax: SOP_VERIFICATION,
            transfer_syntaxes: &[TS_EXPLICIT_VR_LE],
        };
        let params = AssociateRqParams {
            calling_ae: "NEXUSAI",
            called_ae: "PACS_SCP",
            pres_contexts: &[pc],
            max_pdu_length: 65536,
        };
        let pdu = build_associate_rq(&params).unwrap();
        assert_eq!(pdu[0], PDU_A_ASSOCIATE_RQ);
    }

    #[test]
    fn release_rq_rp() {
        let rq = build_release_rq();
        let rp = build_release_rp();
        assert_eq!(rq[0], PDU_A_RELEASE_RQ);
        assert_eq!(rp[0], PDU_A_RELEASE_RP);
        // body length = 4
        let len_rq = u32::from_be_bytes([rq[2], rq[3], rq[4], rq[5]]);
        assert_eq!(len_rq, 4);
    }

    #[test]
    fn cecho_rq_structure() {
        let cmd = build_cecho_rq(1);
        // Must start with group-length tag (0000,0000)
        assert_eq!(cmd[0], 0x00);
        assert_eq!(cmd[1], 0x00);
        assert_eq!(cmd[2], 0x00);
        assert_eq!(cmd[3], 0x00);
        assert!(!cmd.is_empty());
    }

    #[test]
    fn pdata_command_flag() {
        let cmd = build_cecho_rq(1);
        let pdata = build_pdata(1, true, true, &cmd).unwrap();
        assert_eq!(pdata[0], PDU_P_DATA_TF);
        // Byte layout: [0] type, [1] reserved, [2..6] PDU len, [6..10] PDV
        // item len, [10] pres-context-id, [11] message-control.
        // message control byte: bit0 (command) + bit1 (last) = 0x03.
        // (Fixed 2026-09-12: this test previously indexed [10] — the context
        // id — and could never have passed.)
        let mc = pdata[11];
        assert_eq!(mc & 0x03, 0x03);
        assert_eq!(pdata[10], 1); // pres-context-id echoed
    }

    #[test]
    fn cfind_patient_identifier() {
        let id = build_cfind_patient_identifier("PID001", "Smith^John", Some("CT"));
        // PatientID attribute starts with tag (0010,0020) LE = 10 00 20 00
        assert!(id.windows(4).any(|w| w == [0x10, 0x00, 0x20, 0x00]));
    }

    // ─── SCP-side tests ──────────────────────────────────────────────────────

    #[test]
    fn associate_rq_parse_roundtrip() {
        let pc1 = PresContextProposal {
            id: 1,
            abstract_syntax: SOP_VERIFICATION,
            transfer_syntaxes: &[TS_IMPLICIT_VR_LE],
        };
        let pc2 = PresContextProposal {
            id: 3,
            abstract_syntax: SOP_SECONDARY_CAPTURE,
            transfer_syntaxes: &[TS_EXPLICIT_VR_LE, TS_IMPLICIT_VR_LE],
        };
        let params = AssociateRqParams {
            calling_ae: "MODALITY1",
            called_ae: "NEXUSAI-SCP",
            pres_contexts: &[pc1, pc2],
            max_pdu_length: 65536,
        };
        let pdu = build_associate_rq(&params).unwrap();
        let (t, body, consumed) = decode_pdu(&pdu).unwrap();
        assert_eq!(t, PDU_A_ASSOCIATE_RQ);
        assert_eq!(consumed, pdu.len());

        let rq = parse_associate_rq(body).unwrap();
        assert_eq!(rq.protocol_version, 1);
        assert_eq!(ae_title_str(&rq.called_ae), "NEXUSAI-SCP");
        assert_eq!(ae_title_str(&rq.calling_ae), "MODALITY1");
        assert_eq!(rq.pres_contexts.len(), 2);
        assert_eq!(rq.pres_contexts[0].id, 1);
        assert_eq!(rq.pres_contexts[0].abstract_syntax, SOP_VERIFICATION);
        assert_eq!(
            rq.pres_contexts[0].transfer_syntaxes,
            &[TS_IMPLICIT_VR_LE.to_string()]
        );
        assert_eq!(rq.pres_contexts[1].id, 3);
        assert_eq!(rq.pres_contexts[1].abstract_syntax, SOP_SECONDARY_CAPTURE);
        assert_eq!(rq.pres_contexts[1].transfer_syntaxes.len(), 2);
        assert_eq!(rq.max_pdu_length, 65536);
    }

    #[test]
    fn associate_rq_parse_rejects_garbage() {
        // Short of the 68-byte fixed header.
        assert!(matches!(
            parse_associate_rq(&[0u8; 20]),
            Err(DicomError::TooShort)
        ));
        // Fixed header + an item whose declared length overruns the body.
        let mut buf = alloc::vec![0u8; 68];
        buf.extend_from_slice(&[0x20, 0x00, 0xFF, 0xFF]);
        assert!(matches!(
            parse_associate_rq(&buf),
            Err(DicomError::Truncated)
        ));
        // Fixed header only, no presentation context at all.
        let hdr = alloc::vec![0u8; 68];
        assert!(matches!(
            parse_associate_rq(&hdr),
            Err(DicomError::Malformed)
        ));
    }

    #[test]
    fn negotiate_policy_accept_reject() {
        let accept = ParsedPresContext {
            id: 1,
            abstract_syntax: String::from(SOP_VERIFICATION),
            transfer_syntaxes: alloc::vec![String::from(TS_IMPLICIT_VR_LE)],
        };
        assert_eq!(
            negotiate_pres_context(&accept),
            (PC_ACCEPTANCE, Some(TS_IMPLICIT_VR_LE))
        );

        let accept_sc = ParsedPresContext {
            id: 3,
            abstract_syntax: String::from(SOP_SECONDARY_CAPTURE),
            transfer_syntaxes: alloc::vec![
                String::from(TS_EXPLICIT_VR_LE),
                String::from(TS_IMPLICIT_VR_LE)
            ],
        };
        assert_eq!(
            negotiate_pres_context(&accept_sc),
            (PC_ACCEPTANCE, Some(TS_IMPLICIT_VR_LE))
        );

        let wrong_ts = ParsedPresContext {
            id: 5,
            abstract_syntax: String::from(SOP_VERIFICATION),
            transfer_syntaxes: alloc::vec![String::from(TS_EXPLICIT_VR_LE)],
        };
        assert_eq!(
            negotiate_pres_context(&wrong_ts),
            (PC_TRANSFER_SYNTAXES_NOT_SUPPORTED, None)
        );

        let wrong_sop = ParsedPresContext {
            id: 7,
            // Grayscale Softcopy Presentation State: not stored here.
            abstract_syntax: String::from("1.2.840.10008.5.1.4.1.1.11.1"),
            transfer_syntaxes: alloc::vec![String::from(TS_IMPLICIT_VR_LE)],
        };
        assert_eq!(
            negotiate_pres_context(&wrong_sop),
            (PC_ABSTRACT_SYNTAX_NOT_SUPPORTED, None)
        );
    }

    #[test]
    fn associate_ac_structure() {
        let called = pad_ae_title("NEXUSAI-SCP").unwrap();
        let calling = pad_ae_title("MODALITY1").unwrap();
        let replies = [
            PresContextReply {
                id: 1,
                result: PC_ACCEPTANCE,
                transfer_syntax: TS_IMPLICIT_VR_LE,
            },
            PresContextReply {
                id: 3,
                result: PC_ABSTRACT_SYNTAX_NOT_SUPPORTED,
                transfer_syntax: TS_EXPLICIT_VR_LE,
            },
        ];
        let pdu = build_associate_ac(&called, &calling, &replies, 65536).unwrap();
        let (t, body, consumed) = decode_pdu(&pdu).unwrap();
        assert_eq!(t, PDU_A_ASSOCIATE_AC);
        assert_eq!(consumed, pdu.len());
        // Called/calling AE titles echoed verbatim at fixed offsets.
        assert_eq!(&body[4..20], &called);
        assert_eq!(&body[20..36], &calling);
        // AC presentation context items (0x21) present; result bytes 0 and 3.
        // First item length = 4 (id/rsvd/result/rsvd) + 4 (TS sub-item hdr)
        // + 17 ("1.2.840.10008.1.2") = 25 = 0x19.
        assert!(body.windows(4).any(|w| w == [0x21, 0x00, 0x00, 0x19]));
        assert!(body.windows(1).any(|w| w == [PC_ACCEPTANCE]));
        assert!(body
            .windows(1)
            .any(|w| w == [PC_ABSTRACT_SYNTAX_NOT_SUPPORTED]));
        // Our max-PDU sub-item (0x51) present with 65536 = 0x00010000 BE.
        assert!(body
            .windows(8)
            .any(|w| w == [0x51, 0x00, 0x00, 0x04, 0x00, 0x01, 0x00, 0x00]));
    }

    #[test]
    fn associate_rj_structure() {
        let rj = build_associate_rj(RJ_REASON_PROTOCOL_VERSION_NOT_SUPPORTED);
        let (t, body, consumed) = decode_pdu(&rj).unwrap();
        assert_eq!(t, PDU_A_ASSOCIATE_RJ);
        assert_eq!(consumed, 10);
        assert_eq!(
            body,
            &[
                0x00,
                RJ_REJECTED_PERMANENT,
                RJ_SOURCE_SERVICE_PROVIDER_ACSE,
                RJ_REASON_PROTOCOL_VERSION_NOT_SUPPORTED
            ]
        );
    }

    #[test]
    fn abort_structure() {
        let ab = build_abort(ABORT_SOURCE_SERVICE_PROVIDER, ABORT_REASON_UNEXPECTED_PDU);
        let (t, body, _) = decode_pdu(&ab).unwrap();
        assert_eq!(t, PDU_A_ABORT);
        assert_eq!(
            body,
            &[
                0x00,
                0x00,
                ABORT_SOURCE_SERVICE_PROVIDER,
                ABORT_REASON_UNEXPECTED_PDU
            ]
        );
    }

    #[test]
    fn dimse_command_parse_cecho_rq() {
        let cmd = build_cecho_rq(7);
        let parsed = parse_dimse_command(&cmd).unwrap();
        assert_eq!(parsed.command_field, CMD_C_ECHO_RQ);
        assert_eq!(parsed.message_id, 7);
        assert_eq!(parsed.affected_sop_class_uid, SOP_VERIFICATION);
        assert_eq!(parsed.command_data_set_type, 0x0101);
        assert!(parsed.command_group_length > 0);
        assert!(parsed.affected_sop_instance_uid.is_empty());
    }

    #[test]
    fn dimse_command_parse_cstore_rq() {
        let cmd = build_cstore_rq(
            42,
            SOP_SECONDARY_CAPTURE,
            "1.2.826.0.1.3680043.9.7.1.1",
            0x0000,
        );
        let parsed = parse_dimse_command(&cmd).unwrap();
        assert_eq!(parsed.command_field, CMD_C_STORE_RQ);
        assert_eq!(parsed.message_id, 42);
        assert_eq!(parsed.affected_sop_class_uid, SOP_SECONDARY_CAPTURE);
        assert_eq!(
            parsed.affected_sop_instance_uid,
            "1.2.826.0.1.3680043.9.7.1.1"
        );
        assert_eq!(parsed.command_data_set_type, 0x0000);
    }

    #[test]
    fn dimse_command_parse_rejects_garbage() {
        // Non-command group (data group 0x0008) is malformed in a command set.
        let mut bad = Vec::new();
        bad.extend_from_slice(&[0x08, 0x00, 0x00, 0x00]); // group 0x0008
        bad.extend_from_slice(&[0x00, 0x00, 0x00, 0x00]); // len 0
        assert!(matches!(
            parse_dimse_command(&bad),
            Err(DicomError::Malformed)
        ));
        // Declared element length overruns the buffer.
        let mut trunc = Vec::new();
        trunc.extend_from_slice(&[0x00, 0x00, 0x00, 0x01]); // (0000,0100)
        trunc.extend_from_slice(&[0x10, 0x00, 0x00, 0x00]); // len 16, no value
        assert!(matches!(
            parse_dimse_command(&trunc),
            Err(DicomError::Truncated)
        ));
    }

    #[test]
    fn cecho_rsp_roundtrip() {
        let rsp = build_cecho_rsp(9);
        let parsed = parse_dimse_command(&rsp).unwrap();
        assert_eq!(parsed.command_field, CMD_C_ECHO_RSP);
        assert_eq!(parsed.affected_sop_class_uid, SOP_VERIFICATION);
        // (0000,0900) Status element present with value 0x0000.
        // tag LE: 00 00 00 09, len LE: 02 00 00 00, value LE: 00 00
        assert!(rsp
            .windows(10)
            .any(|w| w == [0x00, 0x00, 0x00, 0x09, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00]));
        // Wraps in P-DATA-TF as a complete command PDV.
        let pdata = build_pdata(1, true, true, &rsp).unwrap();
        assert_eq!(pdata[0], PDU_P_DATA_TF);
    }

    #[test]
    fn cstore_rsp_status_encoding() {
        let rsp = build_cstore_rsp(
            3,
            SOP_SECONDARY_CAPTURE,
            "1.2.826.0.1.3680043.9.7.1.2",
            STATUS_REFUSED_OUT_OF_RESOURCES,
        );
        let parsed = parse_dimse_command(&rsp).unwrap();
        assert_eq!(parsed.command_field, CMD_C_STORE_RSP);
        assert_eq!(parsed.affected_sop_class_uid, SOP_SECONDARY_CAPTURE);
        assert_eq!(
            parsed.affected_sop_instance_uid,
            "1.2.826.0.1.3680043.9.7.1.2"
        );
        // Status 0xA700 LE = 00 A7.
        assert!(rsp
            .windows(10)
            .any(|w| w == [0x00, 0x00, 0x00, 0x09, 0x02, 0x00, 0x00, 0x00, 0x00, 0xA7]));
    }
}
