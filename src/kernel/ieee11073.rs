//! IEEE 11073 Personal Health Device (PHD) protocol codec.
//!
//! Implements the ISO/IEEE 11073-20601 communication model for personal health
//! devices (blood pressure monitors, pulse oximeters, glucose meters, weight
//! scales, thermometers) in `no_std + alloc`.
//!
//! # Protocol overview
//!
//! ISO/IEEE 11073-20601 defines an application protocol (optimised exchange
//! protocol, OEP) and a data model used for device-to-manager communication
//! over Bluetooth (HDP), USB (PHDC), and serial transports.
//!
//! This module provides:
//! - MDC nomenclature constants (IEEE 11073-10101)
//! - APDU builders: `Aarq` (association request), `Aare` (association response),
//!   `Prst` (presentation data — measurements), `Rlrq`/`Rlre` (release),
//!   `Abrt` (abort), `Rors` (confirmed event report response)
//! - Measurement record builders for each device specialization
//! - Simple decoder for inbound APDUs
//! - Manager-side payload parsers: `parse_aarq` (association request
//!   validation) and `parse_prst_event_report` (shallow event-report walk —
//!   full MDER attribute-tree decode is deliberately out of scope, see the
//!   parser's documentation)
//!
//! ## Device specializations (2026-12-12, corrected)
//!
//! The table that stood here until 2026-12-12 had invented numbers (blood
//! pressure 10410, glucose 10413, pulse oximeter 10417).  The IEEE document
//! numbers and the nomenclature profile codes (MDC_DEV_SPEC_PROFILE_*,
//! partition 8 - the value is 4096 + the last two digits of the document):
//!
//! | Specialization    | IEEE document | Profile code | Standard config |
//! |-------------------|---------------|--------------|-----------------|
//! | Pulse oximeter    | 11073-10404   | 4100         | 400             |
//! | Blood pressure    | 11073-10407   | 4103         | 700             |
//! | Thermometer       | 11073-10408   | 4104         | 800             |
//! | Weighing scale    | 11073-10415   | 4111         | 1500            |
//! | Glucose meter     | 11073-10417   | 4113         | 1700            |
//!
//! # Wire format (2026-12-12)
//!
//! The APDUs follow the 20601 MDER layout: AARQ carries a DataProtoList
//! with its length and a PhdAssociationInformation in the 0x5079 entry,
//! AARE carries the manager's, PRST wraps the DataApdu in an OCTET STRING,
//! and the DataApdu choices are 0x0100 / 0x0101 / 0x0201.  The values were
//! checked against the Antidote reference headers (`phd_types.h`,
//! `nomenclature.h`) and the standard's annex examples as remembered - not
//! against a test suite or a real agent.  The kernel's own COMPACT scan
//! report (`build_prst_measurements`) is not a standard report and lives on
//! a private event type, `NX_NOTI_SCAN_REPORT_COMPACT`.
//!
//! # Security note
//!
//! All input lengths are bounds-checked; untrusted host/transport data must
//! be validated before being decoded.

#![allow(dead_code)]

extern crate alloc;
use alloc::vec::Vec;

// ─── MDC Nomenclature (ISO/IEEE 11073-10101) ─────────────────────────────────
//
// Partition 2 (SCADA — supervisory control and data acquisition)

/// MDC partition for SCADA (vital-signs measurements).
pub const MDC_PART_SCADA: u16 = 2;
/// MDC partition for device objects.
pub const MDC_PART_OBJ: u16 = 1;
/// MDC partition for dimensions (units).
pub const MDC_PART_DIM: u16 = 4;

// ── Measurements ─────────────────────────────────────────────────────────────
//
// 2026-12-12: SpO2, pulse rate, body temperature and glucose carried
// invented numbers (59904, 59905, 19864, 72695 - the last does not even fit
// the 16-bit code field).  Corrected to the 11073-10101 values.

/// SpO2 percentage (pulse oximetry).
pub const MDC_PULS_OXIM_SAT_O2: u32 = 19_384;
/// Pulse rate from pulse oximeter (bpm).
pub const MDC_PULS_OXIM_PULS_RATE: u32 = 18_458;
/// Non-invasive blood pressure (the compound systolic/diastolic/mean).
pub const MDC_PRESS_BLD_NONINV: u32 = 18_948;
/// Non-invasive systolic blood pressure (mmHg).
pub const MDC_PRESS_BLD_NONINV_SYS: u32 = 18_949;
/// Non-invasive diastolic blood pressure (mmHg).
pub const MDC_PRESS_BLD_NONINV_DIA: u32 = 18_950;
/// Non-invasive mean arterial pressure (mmHg).
pub const MDC_PRESS_BLD_NONINV_MEAN: u32 = 18_951;
/// Pulse rate from a blood pressure monitor (bpm).
pub const MDC_PULS_RATE_NON_INV: u32 = 18_474;
/// Body temperature (°C × 10 → use MDC_DIM_DEGC).
pub const MDC_TEMP_BODY: u32 = 19_292;
/// Body weight (kg).
pub const MDC_MASS_BODY_ACTUAL: u32 = 57_664;
/// Body mass index (kg/m²).
pub const MDC_RATIO_MASS_BODY_LEN_SQ: u32 = 57_680;
/// Blood glucose, capillary whole blood (MDC_CONC_GLU_CAPILLARY_WHOLEBLOOD).
pub const MDC_CONC_GLU_CAPILLARY_WHL: u32 = 29_112;
/// ECG heart rate (bpm).
pub const MDC_ECG_HEART_RATE: u32 = 16_770;
/// Peak expiratory flow rate (L/min).  NOT re-checked on 2026-12-12.
pub const MDC_FLOW_AWAY_EXP_PEAK: u32 = 19_232;
/// Respiratory rate (breaths/min).  NOT re-checked on 2026-12-12.
pub const MDC_RESP_RATE: u32 = 20_490;
/// Step count (dimensionless).  NOT re-checked on 2026-12-12; the value
/// does not fit the compact report's 16-bit code field.
pub const MDC_HF_ACT_STEPS_DAY: u32 = 68_073;

// ── Event types (notifications, partition 3) ─────────────────────────────────
//
// 2026-12-12: `MDC_NOTI_SCAN_REPORT_FIXED` was 0x0D1C, which is the
// configuration report.  The kernel's own compact report had been sent
// under that code; it moved to the private range (0xF000..=0xFFFF) so no
// standard event type means something else here.

/// Configuration report (event-type 3356): the agent describes its objects.
pub const MDC_NOTI_CONFIG: u16 = 0x0D1C;
/// Fixed-format scan report (event-type 3357).
pub const MDC_NOTI_SCAN_REPORT_FIXED: u16 = 0x0D1D;
/// Variable-format scan report (event-type 3358).
pub const MDC_NOTI_SCAN_REPORT_VAR: u16 = 0x0D1E;
/// Multi-person fixed-format scan report (event-type 3359).
pub const MDC_NOTI_SCAN_REPORT_MP_FIXED: u16 = 0x0D1F;
/// Multi-person variable-format scan report (event-type 3360).
pub const MDC_NOTI_SCAN_REPORT_MP_VAR: u16 = 0x0D20;
/// NexusAI compact scan report (PRIVATE event type, not in the standard):
/// `data-req-id (2) | scan-report-no (2) | count (2) | entry-length (2)`,
/// then per entry `handle (2) | code (2) | unit (2) | value i16 (2) |
/// precision (2)`.  What `build_prst_measurements` emits.
pub const NX_NOTI_SCAN_REPORT_COMPACT: u16 = 0xF001;
/// dev-config-id of an agent that reports in the compact form: an
/// extended configuration id (0x4000..=0x7FFF, "NX") the manager knows
/// without a configuration report.
pub const NX_CONFIG_COMPACT: u16 = 0x4E58;

// ── Units (MDC_PART_DIM) ─────────────────────────────────────────────────────

/// Percentage (%).
pub const MDC_DIM_PERCENT: u16 = 544;
/// Beats per minute (bpm).
pub const MDC_DIM_BEAT_PER_MIN: u16 = 2720;
/// mmHg (millimetres of mercury).
pub const MDC_DIM_MMHG: u16 = 3872;
/// Degrees Celsius (°C).
pub const MDC_DIM_DEGC: u16 = 6048;
/// Kilograms (kg).
pub const MDC_DIM_KILO_G: u16 = 1731;
/// kg/m² (BMI unit).
pub const MDC_DIM_KG_PER_M_SQ: u16 = 1952;
/// mmol/L (millimoles per litre).  2026-12-12: was 2130, which is mg/dL.
pub const MDC_DIM_MILLI_MOLE_PER_L: u16 = 4722;
/// mg/dL (milligrams per decilitre).
pub const MDC_DIM_MILLI_G_PER_DL: u16 = 2130;
/// Litres per minute (L/min).  NOT re-checked on 2026-12-12.
pub const MDC_DIM_L_PER_MIN: u16 = 3968;
/// Dimensionless / counts.
pub const MDC_DIM_DIMLESS: u16 = 512;

// ─── Device specialisation identifiers ───────────────────────────────────────

/// Nomenclature profile codes (MDC_DEV_SPEC_PROFILE_*).  2026-12-12: the
/// values were invented 104xx-style numbers.  Pulse oximeter, blood
/// pressure, thermometer, scale and glucose are checked against the
/// reference header; the others follow the same rule (4096 + the last two
/// digits of the IEEE document number) and are NOT separately checked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u16)]
pub enum DeviceSpecialization {
    /// Generic / multi-specialization device (MDC_DEV_SPEC_PROFILE_HYDRA).
    Generic = 4096,
    /// Peak flow meter (11073-10421).
    PeakFlow = 4117,
    /// Basic ECG (11073-10406).
    Cardiovascular = 4102,
    /// Body thermometer (11073-10408).
    Thermometer = 4104,
    /// Blood pressure monitor (11073-10407).
    BloodPressure = 4103,
    /// Glucose meter (11073-10417).
    GlucoseMeter = 4113,
    /// Body weight scale (11073-10415).
    WeightScale = 4111,
    /// Pulse oximeter (11073-10404).
    PulseOximeter = 4100,
    /// Cardiovascular fitness and activity monitor (11073-10441).
    StepCounter = 4137,
}

impl DeviceSpecialization {
    pub fn as_u16(self) -> u16 {
        self as u16
    }

    pub fn from_u16(v: u16) -> Option<Self> {
        Some(match v {
            4096 => Self::Generic,
            4117 => Self::PeakFlow,
            4102 => Self::Cardiovascular,
            4104 => Self::Thermometer,
            4103 => Self::BloodPressure,
            4113 => Self::GlucoseMeter,
            4111 => Self::WeightScale,
            4100 => Self::PulseOximeter,
            4137 => Self::StepCounter,
            _ => return None,
        })
    }
}

// ─── Association constants (ISO/IEEE 11073-20601 §8.7, Annex A) ─────────────

/// Association version 1 (bit 0 of the 32-bit assoc-version field set).
pub const ASSOC_VERSION_1: u32 = 0x8000_0000;

/// Data protocol identifier for the 20601 optimised exchange protocol
/// (MDC data-proto-id, 11073-20601 Annex A).
pub const DATA_PROTO_ID_20601: u16 = 0x5079;

/// PhdAssociationInformation fields.
pub const PROTOCOL_VERSION_1: u32 = 0x8000_0000;
/// encoding-rules bit: MDER (the only encoding this code speaks).
pub const ENCODING_MDER: u16 = 0x8000;
pub const NOMENCLATURE_VERSION_1: u32 = 0x8000_0000;
pub const SYS_TYPE_MANAGER: u32 = 0x8000_0000;
pub const SYS_TYPE_AGENT: u32 = 0x0080_0000;
/// Length of a PhdAssociationInformation with an 8-byte system-id and an
/// empty option list.
pub const PHD_ASSOC_INFO_LEN: usize = 38;

// ── DataApdu choice values (11073-20601 §8.7.4 / Annex B) ────────────────────
//
// 2026-12-12: the two roiv values were 0x0101 / 0x0102.  With those a real
// agent's CONFIRMED report (0x0101) was handled as unconfirmed, no response
// was sent, and the agent timed out.

/// `roiv-cmip-event-report` — unconfirmed data report (no response expected).
pub const ROIV_CMIP_EVENT_REPORT: u16 = 0x0100;
/// `roiv-cmip-confirmed-event-report` — confirmed report; the manager MUST
/// answer with `rors-cmip-confirmed-event-report` (0x0201).
pub const ROIV_CMIP_CONFIRMED_EVENT_REPORT: u16 = 0x0101;
/// `rors-cmip-confirmed-event-report` — response to a confirmed report.
pub const RORS_CMIP_CONFIRMED_EVENT_REPORT: u16 = 0x0201;

// ── AARE result codes (AssociateResult, 11073-20601 Annex A.4) ───────────────
//
// 2026-12-12: "no common protocol" was 3, which is accepted-unknown-config:
// a refused agent was told it had been accepted.

/// Association accepted.
pub const AARE_ACCEPTED: u16 = 0;
/// Rejected permanently (caller should not retry).
pub const AARE_REJECTED_PERMANENT: u16 = 1;
/// Rejected transiently (caller may retry later).
pub const AARE_REJECTED_TRANSIENT: u16 = 2;
/// Accepted, but the manager does not know the agent's configuration: the
/// agent sends its configuration report next.
pub const AARE_ACCEPTED_UNKNOWN_CONFIG: u16 = 3;
/// No common data protocol (peer did not offer DATA_PROTO_ID_20601).
pub const AARE_REJECTED_NO_COMMON_PROTOCOL: u16 = 4;
/// No common parameter (e.g. the agent does not offer MDER).
pub const AARE_REJECTED_NO_COMMON_PARAMETER: u16 = 5;
pub const AARE_REJECTED_UNKNOWN: u16 = 6;
pub const AARE_REJECTED_UNAUTHORIZED: u16 = 7;
/// The assoc-version is not one this manager speaks.
pub const AARE_REJECTED_UNSUPPORTED_ASSOC_VERSION: u16 = 8;

// ── ConfigResult (answer to a configuration report) ──────────────────────────

pub const CONFIG_ACCEPTED: u16 = 0;
pub const CONFIG_UNSUPPORTED: u16 = 1;
pub const CONFIG_STANDARD_UNKNOWN: u16 = 2;

// ── ABRT reason codes (11073-20601 Annex A.5) ────────────────────────────────

/// Abort reason undefined (also used for protocol/sequencing violations).
pub const ABRT_REASON_UNDEFINED: u16 = 0;
/// Abort reason buffer overflow.
pub const ABRT_REASON_BUFFER_OVERFLOW: u16 = 1;
/// Abort reason response timeout.
pub const ABRT_REASON_RESPONSE_TIMEOUT: u16 = 2;

// ─── APDU types (ISO/IEEE 11073-20601 §8.3) ──────────────────────────────────

/// IEEE 11073-20601 APDU type field (first 2 bytes).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u16)]
pub enum ApduChoice {
    /// Association request (from agent/device).
    Aarq = 0xE200,
    /// Association response (from manager).
    Aare = 0xE300,
    /// Release request.
    Rlrq = 0xE400,
    /// Release response.
    Rlre = 0xE500,
    /// Abort.
    Abrt = 0xE600,
    /// Presentation data (measurements).
    Prst = 0xE700,
}

// ─── Result type ─────────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ieee11073Error {
    /// Buffer too short to contain a valid APDU.
    TooShort,
    /// Unknown or unsupported APDU choice tag.
    UnknownApdu,
    /// Payload length field inconsistent with buffer size.
    LengthMismatch,
    /// Measurement value out of representable range.
    ValueOutOfRange,
    /// Association version not supported (only ASSOC_VERSION_1).
    UnsupportedVersion,
    /// Data-proto-list does not offer DATA_PROTO_ID_20601.
    UnsupportedProtocol,
    /// Field layout structurally invalid (truncated/overlapping counts).
    Malformed,
    /// PRST DataApdu choice is not an event report.
    NotEventReport,
    /// The agent does not offer MDER encoding (2026-12-12).
    UnsupportedEncoding,
}

// ─── Typed measurement value ──────────────────────────────────────────────────

/// A single IEEE 11073 measurement observation.
pub struct Measurement {
    /// MDC nomenclature code identifying the observed quantity.
    pub mdc_code: u32,
    /// MDC dimension (unit) code.
    pub mdc_unit: u16,
    /// Value as a 16-bit signed fixed-point integer.
    /// Interpret using the `precision` field: actual = value × 10^(-precision).
    pub value: i16,
    /// Decimal precision: number of fractional digits.
    pub precision: u8,
}

impl Measurement {
    /// Convenience: temperature in °C (stored as value×10, precision=1).
    pub fn temperature_celsius(tenths: i16) -> Self {
        Measurement {
            mdc_code: MDC_TEMP_BODY,
            mdc_unit: MDC_DIM_DEGC,
            value: tenths,
            precision: 1,
        }
    }
    /// SpO2 percentage (0–100).
    pub fn spo2_percent(pct: i16) -> Self {
        Measurement {
            mdc_code: MDC_PULS_OXIM_SAT_O2,
            mdc_unit: MDC_DIM_PERCENT,
            value: pct,
            precision: 0,
        }
    }
    /// Pulse rate (bpm).
    pub fn pulse_rate(bpm: i16) -> Self {
        Measurement {
            mdc_code: MDC_PULS_OXIM_PULS_RATE,
            mdc_unit: MDC_DIM_BEAT_PER_MIN,
            value: bpm,
            precision: 0,
        }
    }
    /// Systolic blood pressure (mmHg).
    pub fn bp_systolic(mmhg: i16) -> Self {
        Measurement {
            mdc_code: MDC_PRESS_BLD_NONINV_SYS,
            mdc_unit: MDC_DIM_MMHG,
            value: mmhg,
            precision: 0,
        }
    }
    /// Diastolic blood pressure (mmHg).
    pub fn bp_diastolic(mmhg: i16) -> Self {
        Measurement {
            mdc_code: MDC_PRESS_BLD_NONINV_DIA,
            mdc_unit: MDC_DIM_MMHG,
            value: mmhg,
            precision: 0,
        }
    }
    /// Mean arterial pressure (mmHg).
    pub fn bp_mean(mmhg: i16) -> Self {
        Measurement {
            mdc_code: MDC_PRESS_BLD_NONINV_MEAN,
            mdc_unit: MDC_DIM_MMHG,
            value: mmhg,
            precision: 0,
        }
    }
    /// Body weight in kg×10 (precision=1 → e.g. 750 = 75.0 kg).
    pub fn weight_kg_tenths(tenths: i16) -> Self {
        Measurement {
            mdc_code: MDC_MASS_BODY_ACTUAL,
            mdc_unit: MDC_DIM_KILO_G,
            value: tenths,
            precision: 1,
        }
    }
    /// Blood glucose in mmol/L×100 (precision=2 → e.g. 510 = 5.10 mmol/L).
    pub fn glucose_mmol_hundredths(v: i16) -> Self {
        Measurement {
            mdc_code: MDC_CONC_GLU_CAPILLARY_WHL,
            mdc_unit: MDC_DIM_MILLI_MOLE_PER_L,
            value: v,
            precision: 2,
        }
    }
    /// ECG heart rate (bpm).
    pub fn heart_rate(bpm: i16) -> Self {
        Measurement {
            mdc_code: MDC_ECG_HEART_RATE,
            mdc_unit: MDC_DIM_BEAT_PER_MIN,
            value: bpm,
            precision: 0,
        }
    }
}

// ─── APDU builders ───────────────────────────────────────────────────────────

fn apdu(choice: ApduChoice, payload: &[u8]) -> Vec<u8> {
    let len = payload.len() as u16;
    let mut out = Vec::with_capacity(4 + payload.len());
    out.extend_from_slice(&(choice as u16).to_be_bytes());
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(payload);
    out
}

/// PhdAssociationInformation (38 bytes): protocol-version (4) |
/// encoding-rules (2) | nomenclature-version (4) | functional-units (4) |
/// system-type (4) | system-id: length (2) + 8 | dev-config-id (2) |
/// data-req-mode-capab: flags (2) + init-agent-count (1) +
/// init-manager-count (1) | option-list: count (2) + length (2).
fn phd_assoc_info(
    system_type: u32,
    system_id: &[u8; 8],
    dev_config_id: u16,
    data_req_mode_flags: u16,
    init_agent_count: u8,
) -> Vec<u8> {
    let mut p: Vec<u8> = Vec::with_capacity(PHD_ASSOC_INFO_LEN);
    p.extend_from_slice(&PROTOCOL_VERSION_1.to_be_bytes());
    p.extend_from_slice(&ENCODING_MDER.to_be_bytes());
    p.extend_from_slice(&NOMENCLATURE_VERSION_1.to_be_bytes());
    p.extend_from_slice(&0u32.to_be_bytes()); // functional-units: none
    p.extend_from_slice(&system_type.to_be_bytes());
    p.extend_from_slice(&[0x00, 0x08]);
    p.extend_from_slice(system_id);
    p.extend_from_slice(&dev_config_id.to_be_bytes());
    p.extend_from_slice(&data_req_mode_flags.to_be_bytes());
    p.push(init_agent_count);
    p.push(0); // data-req-init-manager-count
    p.extend_from_slice(&[0, 0, 0, 0]); // option-list: empty
    p
}

/// Build an `AARQ` (Association Request) APDU for a device agent.
///
/// `system_id` is the 8-byte device IEEE EUI-64 identifier.
/// `config_id` is the agent's dev-config-id; 0 selects `NX_CONFIG_COMPACT`,
/// the configuration of an agent that reports with
/// `build_prst_measurements`.
///
/// `specialization` is kept for the callers (Python `ieee11073.build_aarq`)
/// but is NOT on the wire: a 20601 association request does not carry the
/// specialization (it is an attribute of the agent's MDS object).  Until
/// 2026-12-12 this builder wrote it into the dev-config-id position of a
/// layout `parse_aarq` could not read.
pub fn build_aarq(
    system_id: &[u8; 8],
    specialization: DeviceSpecialization,
    config_id: u16,
) -> Vec<u8> {
    let _ = specialization;
    let config = if config_id == 0 {
        NX_CONFIG_COMPACT
    } else {
        config_id
    };
    // flags 0x0001 = agent-initiated data reports supported, one at a time.
    let info = phd_assoc_info(SYS_TYPE_AGENT, system_id, config, 0x0001, 1);
    let mut payload: Vec<u8> = Vec::new();
    payload.extend_from_slice(&ASSOC_VERSION_1.to_be_bytes());
    // DataProtoList: count (2) | length (2) | DataProto: id (2) + info.
    payload.extend_from_slice(&[0x00, 0x01]);
    payload.extend_from_slice(&((info.len() + 4) as u16).to_be_bytes());
    payload.extend_from_slice(&DATA_PROTO_ID_20601.to_be_bytes());
    payload.extend_from_slice(&(info.len() as u16).to_be_bytes());
    payload.extend_from_slice(&info);
    apdu(ApduChoice::Aarq, &payload)
}

/// Build an `AARE` (Association Response) APDU.
///
/// `result` is an `AARE_*` code.  For the two accepting results the
/// selected-data-proto carries the manager's PhdAssociationInformation
/// (system-type manager, `manager_system_id`, dev-config-id 0); for a
/// rejection it is empty (data-proto-id 0, length 0).  2026-12-12: the
/// payload used to be `result + 0x8000`, with no selected-data-proto.
pub fn build_aare(result: u16, manager_system_id: &[u8; 8]) -> Vec<u8> {
    let mut payload: Vec<u8> = Vec::new();
    payload.extend_from_slice(&result.to_be_bytes());
    if result == AARE_ACCEPTED || result == AARE_ACCEPTED_UNKNOWN_CONFIG {
        let info = phd_assoc_info(SYS_TYPE_MANAGER, manager_system_id, 0, 0, 0);
        payload.extend_from_slice(&DATA_PROTO_ID_20601.to_be_bytes());
        payload.extend_from_slice(&(info.len() as u16).to_be_bytes());
        payload.extend_from_slice(&info);
    } else {
        payload.extend_from_slice(&[0, 0, 0, 0]);
    }
    apdu(ApduChoice::Aare, &payload)
}

/// Build a rejecting `AARE` with an explicit `AARE_REJECTED_*` code.
pub fn build_aare_rejected(result: u16) -> Vec<u8> {
    build_aare(result, &[0; 8])
}

/// Build an `RLRQ` (Release Request) APDU.
///
/// `reason` — 0 = normal (default).
pub fn build_rlrq(reason: u16) -> Vec<u8> {
    build_release(ApduChoice::Rlrq, reason)
}

/// Build an `RLRE` (Release Response) APDU.
pub fn build_rlre(reason: u16) -> Vec<u8> {
    build_release(ApduChoice::Rlre, reason)
}

/// Build an `ABRT` (Abort) APDU.  Same 2-byte reason layout as RLRQ/RLRE
/// (`ABRT_REASON_*` constants, 11073-20601 Annex A.5).
pub fn build_abrt(reason: u16) -> Vec<u8> {
    build_release(ApduChoice::Abrt, reason)
}

fn build_release(choice: ApduChoice, reason: u16) -> Vec<u8> {
    let mut out = Vec::with_capacity(6);
    out.push((choice as u16 >> 8) as u8);
    out.push((choice as u16 & 0xFF) as u8);
    out.push(0x00);
    out.push(0x02); // length = 2
    out.push((reason >> 8) as u8);
    out.push((reason & 0xFF) as u8);
    out
}

/// Wrap a DataApdu in a `PRST` APDU.  The PRST value is an OCTET STRING:
/// `E7 00 | length (2) | octet-string length (2) | DataApdu`.
fn prst(data_apdu: &[u8]) -> Vec<u8> {
    let mut payload: Vec<u8> = Vec::with_capacity(2 + data_apdu.len());
    payload.extend_from_slice(&(data_apdu.len() as u16).to_be_bytes());
    payload.extend_from_slice(data_apdu);
    apdu(ApduChoice::Prst, &payload)
}

/// Build a `PRST` (Presentation Data) APDU containing one or more
/// measurements in the NexusAI COMPACT scan report
/// (`NX_NOTI_SCAN_REPORT_COMPACT`, a private event type - this is not the
/// standard fixed-format report, whose entries are laid out by the agent's
/// configuration).
///
/// # Wire format
/// ```text
/// PRST (2) | length (2) | octet-string length (2)
///     | DataApdu: invoke-id (2) | choice 0x0100 roiv-cmip-event-report (2) | length (2)
///     | EventReportArgumentSimple: obj-handle=0 (2) | event-time=0xFFFFFFFF (4)
///         | event-type=0xF001 (2) | event-info length (2)
///     | data-req-id (2) | scan-report-no (2) | count (2) | entry-length=10 (2)
///     | per entry: handle (2) | code (2) | unit (2) | value i16 (2) | precision (2)
/// ```
pub fn build_prst_measurements(invoke_id: u16, measurements: &[Measurement]) -> Vec<u8> {
    // ── Build observation list ────────────────────────────────────────────────
    let mut obs_list: Vec<u8> = Vec::new();
    let count = measurements.len() as u16;
    obs_list.push((count >> 8) as u8);
    obs_list.push((count & 0xFF) as u8);
    // obs-scan-fixed-length (2) — fixed size of one entry below
    // (handle 2 + mdc 2 + unit 2 + value 2 + precision 2 = 10).  Added
    // 2026-09: the pre-manager version of this builder omitted the field,
    // which made the emitted ScanReportInfoFixed unparseable by a strict
    // 20601 receiver (and by parse_prst_event_report below).
    const OBS_SCAN_FIXED_ENTRY_LEN: u16 = 10;
    obs_list.push((OBS_SCAN_FIXED_ENTRY_LEN >> 8) as u8);
    obs_list.push((OBS_SCAN_FIXED_ENTRY_LEN & 0xFF) as u8);
    for m in measurements {
        // Compact entry:
        // obj-handle (2) | mdc_code (2) | unit (2) | value (2) | precision (2)
        obs_list.extend_from_slice(&[0x00, 0x01]); // handle = MDS attribute 1
        obs_list.push((m.mdc_code >> 8) as u8);
        obs_list.push((m.mdc_code & 0xFF) as u8);
        obs_list.push((m.mdc_unit >> 8) as u8);
        obs_list.push((m.mdc_unit & 0xFF) as u8);
        obs_list.push(((m.value as u16) >> 8) as u8);
        obs_list.push((m.value as u16 & 0xFF) as u8);
        obs_list.push(0x00);
        obs_list.push(m.precision);
    }

    // ── Scan report header ───────────────────────────────────────────────────
    let mut scan_report: Vec<u8> = Vec::new();
    // data-req-id=0, scan-report-no=0
    scan_report.extend_from_slice(&[0x00, 0x00, 0x00, 0x00]);
    scan_report.extend_from_slice(&obs_list);

    // ── EventReportArgumentSimple ────────────────────────────────────────────
    let mut event_arg: Vec<u8> = Vec::new();
    // obj-handle = 0 (MDS)
    event_arg.extend_from_slice(&[0x00, 0x00]);
    // event-time = 0xFFFFFFFF (use manager time)
    event_arg.extend_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF]);
    event_arg.extend_from_slice(&NX_NOTI_SCAN_REPORT_COMPACT.to_be_bytes());
    event_arg.extend_from_slice(&(scan_report.len() as u16).to_be_bytes());
    event_arg.extend_from_slice(&scan_report);

    // ── DataApdu ─────────────────────────────────────────────────────────────
    let mut data_apdu: Vec<u8> = Vec::new();
    data_apdu.extend_from_slice(&invoke_id.to_be_bytes());
    data_apdu.extend_from_slice(&ROIV_CMIP_EVENT_REPORT.to_be_bytes());
    data_apdu.extend_from_slice(&(event_arg.len() as u16).to_be_bytes());
    data_apdu.extend_from_slice(&event_arg);
    prst(&data_apdu)
}

/// Build a `PRST` APDU carrying `rors-cmip-confirmed-event-report` (0x0201)
/// with the given event-reply-info.  EventReportResultSimple: obj-handle
/// (2) | currentTime (4) | event-type (2) | event-reply-info length (2) +
/// bytes.
pub fn build_rors_event_report(
    invoke_id: u16,
    obj_handle: u16,
    event_time: u32,
    event_type: u16,
    reply_info: &[u8],
) -> Vec<u8> {
    let mut reply: Vec<u8> = Vec::new();
    reply.extend_from_slice(&obj_handle.to_be_bytes());
    reply.extend_from_slice(&event_time.to_be_bytes());
    reply.extend_from_slice(&event_type.to_be_bytes());
    reply.extend_from_slice(&(reply_info.len() as u16).to_be_bytes());
    reply.extend_from_slice(reply_info);

    let mut data_apdu: Vec<u8> = Vec::new();
    data_apdu.extend_from_slice(&invoke_id.to_be_bytes());
    data_apdu.extend_from_slice(&RORS_CMIP_CONFIRMED_EVENT_REPORT.to_be_bytes());
    data_apdu.extend_from_slice(&(reply.len() as u16).to_be_bytes());
    data_apdu.extend_from_slice(&reply);
    prst(&data_apdu)
}

/// Build a `PRST` APDU carrying `rors-cmip-confirmed-event-report` (0x0201) —
/// the mandatory manager response to a confirmed event report
/// (ROIV_CMIP_CONFIRMED_EVENT_REPORT).  Per 11073-20601 §8.7.4 a confirmed
/// report that receives no RORS leaves the agent's invoke outstanding; the
/// reply carries the echoed invoke-id/obj-handle/event-time/event-type and an
/// EMPTY event-reply-info (length 0) — the manager acknowledges receipt
/// without returning decoded attributes.
pub fn build_rors_confirmed_event_report(
    invoke_id: u16,
    obj_handle: u16,
    event_time: u32,
    event_type: u16,
) -> Vec<u8> {
    build_rors_event_report(invoke_id, obj_handle, event_time, event_type, &[])
}

/// The response to a confirmed CONFIGURATION report (2026-12-12): the
/// event-reply-info is a ConfigReportRsp, `config-report-id (2) |
/// config-result (2)` with a `CONFIG_*` result.
pub fn build_rors_config_report(
    invoke_id: u16,
    obj_handle: u16,
    event_time: u32,
    config_report_id: u16,
    config_result: u16,
) -> Vec<u8> {
    let mut rsp = [0u8; 4];
    rsp[..2].copy_from_slice(&config_report_id.to_be_bytes());
    rsp[2..].copy_from_slice(&config_result.to_be_bytes());
    build_rors_event_report(invoke_id, obj_handle, event_time, MDC_NOTI_CONFIG, &rsp)
}

// ─── APDU decoder ─────────────────────────────────────────────────────────────

/// Decoded APDU header (type + payload slice).
pub struct DecodedApdu<'a> {
    pub choice: ApduChoice,
    pub payload: &'a [u8],
}

/// Decode the APDU type and extract the payload slice.
///
/// Does not interpret the payload — callers can examine `choice` and parse
/// `payload` according to the specific APDU structure.
pub fn decode_apdu(buf: &[u8]) -> Result<DecodedApdu<'_>, Ieee11073Error> {
    if buf.len() < 4 {
        return Err(Ieee11073Error::TooShort);
    }
    let tag = (buf[0] as u16) << 8 | buf[1] as u16;
    let dlen = (buf[2] as u16) << 8 | buf[3] as u16;
    if buf.len() < 4 + dlen as usize {
        return Err(Ieee11073Error::LengthMismatch);
    }
    let choice = match tag {
        0xE200 => ApduChoice::Aarq,
        0xE300 => ApduChoice::Aare,
        0xE400 => ApduChoice::Rlrq,
        0xE500 => ApduChoice::Rlre,
        0xE600 => ApduChoice::Abrt,
        0xE700 => ApduChoice::Prst,
        _ => return Err(Ieee11073Error::UnknownApdu),
    };
    Ok(DecodedApdu {
        choice,
        payload: &buf[4..4 + dlen as usize],
    })
}

/// Extract the association-accepted flag from an `AARE` payload.
///
/// Returns `true` if the manager accepted the association: result 0
/// (accepted) or 3 (accepted-unknown-config - the agent must now send its
/// configuration report).
pub fn aare_accepted(payload: &[u8]) -> bool {
    if payload.len() < 2 {
        return false;
    }
    let result = (payload[0] as u16) << 8 | payload[1] as u16;
    result == AARE_ACCEPTED || result == AARE_ACCEPTED_UNKNOWN_CONFIG
}

// ─── Manager-side payload parsers ─────────────────────────────────────────────
//
// Strict, bounded, fail-closed: any structural inconsistency is a structured
// error, never a partially-filled info struct.  PHI note (HIPAA §164.312(b)):
// these parsers return protocol METADATA only (ids, counts, handles) — no
// measurement values are decoded.

/// Validated AARQ payload (AssociateRequest, 11073-20601 §8.7.3.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AarqInfo {
    /// assoc-version (validated against ASSOC_VERSION_1).
    pub assoc_version: u32,
    /// data-proto-id of the FIRST data-proto-list entry (the 20601 entry is
    /// separately guaranteed present by parse_aarq).
    pub data_proto_id: u16,
    /// dev-config-id from the agent's PhdAssociationInformation.
    pub dev_config_id: u16,
    /// data-req-mode-flags from the PhdAssociationInformation.
    pub data_req_mode_flags: u16,
    /// The agent's 8-byte system-id (2026-12-12).  SELF-ASSERTED: a label,
    /// never an access decision.
    pub system_id: [u8; 8],
    /// encoding-rules offered (the MDER bit is guaranteed set).
    pub encoding_rules: u16,
}

fn be16(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(b.get(at..at + 2)?.try_into().ok()?))
}

fn be32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

/// Parse and validate an AARQ payload.
///
/// Wire layout (MDER, 11073-20601 §8.7.3.1; 2026-12-12 - the earlier
/// version read the DataProtoList without its length and looked for the
/// association information AFTER the list):
///
/// ```text
/// assoc-version (4) | data-proto-list: count (2), length (2),
///     per entry: data-proto-id (2) + data-proto-info-length (2) + info
/// info of the 0x5079 entry = PhdAssociationInformation:
///     protocol-version (4) + encoding-rules (2) + nomenclature-version (4) +
///     functional-units (4) + system-type (4) + system-id (length 2 = 8, 8) +
///     dev-config-id (2) + data-req-mode-flags (2) +
///     data-req-init-agent-count (1) + data-req-init-manager-count (1) +
///     option-list (count 2 + length 2 + …)
/// ```
///
/// Validation: assoc-version must be ASSOC_VERSION_1 (`UnsupportedVersion`),
/// the list must contain a DATA_PROTO_ID_20601 entry
/// (`UnsupportedProtocol`), that entry must offer MDER
/// (`UnsupportedEncoding`) and come from an agent with an 8-byte system-id;
/// every length must be exact.
pub fn parse_aarq(payload: &[u8]) -> Result<AarqInfo, Ieee11073Error> {
    if payload.len() < 8 {
        return Err(Ieee11073Error::TooShort);
    }
    let assoc_version = be32(payload, 0).ok_or(Ieee11073Error::TooShort)?;
    if assoc_version != ASSOC_VERSION_1 {
        return Err(Ieee11073Error::UnsupportedVersion);
    }
    let count = be16(payload, 4).ok_or(Ieee11073Error::TooShort)?;
    let list_len = usize::from(be16(payload, 6).ok_or(Ieee11073Error::TooShort)?);
    if payload.len() - 8 != list_len {
        return Err(Ieee11073Error::LengthMismatch);
    }

    let mut pos = 8usize;
    let mut first_proto_id = 0u16;
    let mut info20601: Option<&[u8]> = None;
    for i in 0..count {
        let proto_id = be16(payload, pos).ok_or(Ieee11073Error::Malformed)?;
        let info_len = usize::from(be16(payload, pos + 2).ok_or(Ieee11073Error::Malformed)?);
        pos += 4;
        let info = payload
            .get(pos..pos + info_len)
            .ok_or(Ieee11073Error::LengthMismatch)?;
        pos += info_len;
        if i == 0 {
            first_proto_id = proto_id;
        }
        if proto_id == DATA_PROTO_ID_20601 && info20601.is_none() {
            info20601 = Some(info);
        }
    }
    if pos != payload.len() {
        return Err(Ieee11073Error::LengthMismatch);
    }
    let info = info20601.ok_or(Ieee11073Error::UnsupportedProtocol)?;

    if info.len() < PHD_ASSOC_INFO_LEN {
        return Err(Ieee11073Error::Malformed);
    }
    let encoding_rules = be16(info, 4).ok_or(Ieee11073Error::Malformed)?;
    if encoding_rules & ENCODING_MDER == 0 {
        return Err(Ieee11073Error::UnsupportedEncoding);
    }
    let system_type = be32(info, 14).ok_or(Ieee11073Error::Malformed)?;
    // A manager-type peer is role confusion; an agent sets the agent bit.
    if system_type & SYS_TYPE_AGENT == 0 {
        return Err(Ieee11073Error::Malformed);
    }
    if be16(info, 18) != Some(8) {
        return Err(Ieee11073Error::Malformed);
    }
    let mut system_id = [0u8; 8];
    system_id.copy_from_slice(info.get(20..28).ok_or(Ieee11073Error::Malformed)?);
    let dev_config_id = be16(info, 28).ok_or(Ieee11073Error::Malformed)?;
    let data_req_mode_flags = be16(info, 30).ok_or(Ieee11073Error::Malformed)?;
    // option-list: count (2) + length (2) + entries, to the end of the info.
    let opt_len = usize::from(be16(info, 36).ok_or(Ieee11073Error::Malformed)?);
    if info.len() - PHD_ASSOC_INFO_LEN != opt_len {
        return Err(Ieee11073Error::LengthMismatch);
    }

    Ok(AarqInfo {
        assoc_version,
        data_proto_id: first_proto_id,
        dev_config_id,
        data_req_mode_flags,
        system_id,
        encoding_rules,
    })
}

/// Shallow walk of a PRST event report (DataApdu roiv-cmip-event-report /
/// roiv-cmip-confirmed-event-report).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EventReportInfo {
    /// DataApdu invoke-id (echoed in the RORS for confirmed reports).
    pub invoke_id: u16,
    /// True for roiv-cmip-confirmed-event-report (0x0101) — the manager MUST
    /// answer with build_rors_confirmed_event_report.
    pub confirmed: bool,
    /// Handle of the reporting object (0 = MDS).
    pub obj_handle: u16,
    /// Event timestamp as sent (0xFFFFFFFF = "use manager time").
    pub event_time: u32,
    /// MDC event-type code (e.g. MDC_NOTI_SCAN_REPORT_FIXED).
    pub event_type: u16,
    /// Length of the event-info blob in bytes.
    pub event_info_len: u16,
    /// Best-effort measurement/observation count.  `Some(n)` only for
    /// NX_NOTI_SCAN_REPORT_COMPACT, where the count is framed
    /// by an explicit entry length; `None` for every other event-type —
    /// decoding full MDER attribute trees (config reports, PM-store,
    /// variable scans) is deliberately OUT OF SCOPE for this shallow walk,
    /// so callers never mistake an uncounted report for an empty one.
    /// (The standard scan reports are decoded by `ieee11073_obs`.)
    pub measurement_count: Option<u16>,
    /// config-report-id of an MDC_NOTI_CONFIG report (2026-12-12).
    pub config_report_id: Option<u16>,
}

/// Offset of the event-info inside a PRST payload: octet-string length (2)
/// + DataApdu header (6) + EventReportArgumentSimple header (10).
pub const PRST_EVENT_INFO_OFFSET: usize = 18;

/// Parse a PRST payload as an event report.
///
/// `payload` is the PRST APDU's value: `octet-string length (2) | DataApdu`.
///
/// STRICT framing: every length field must be exact (the octet-string
/// length covers the DataApdu, choice-length precisely the DataApdu tail,
/// event-info-length precisely the remainder) —
/// a peer sending sloppy length fields gets a structured error, never a
/// partially decoded report.  Only the header metadata and the
/// compact-report observation count are decoded; measurement VALUES are
/// PHI and are not touched here.
pub fn parse_prst_event_report(payload: &[u8]) -> Result<EventReportInfo, Ieee11073Error> {
    // Octet-string length (2), then the DataApdu header: invoke-id (2) +
    // choice (2) + choice-length (2).
    if payload.len() < 8 {
        return Err(Ieee11073Error::TooShort);
    }
    let octets = (payload[0] as usize) << 8 | payload[1] as usize;
    if payload.len() - 2 != octets {
        return Err(Ieee11073Error::LengthMismatch);
    }
    let payload = &payload[2..];
    let invoke_id = (payload[0] as u16) << 8 | payload[1] as u16;
    let choice = (payload[2] as u16) << 8 | payload[3] as u16;
    let choice_len = (payload[4] as usize) << 8 | payload[5] as usize;
    if choice != ROIV_CMIP_EVENT_REPORT && choice != ROIV_CMIP_CONFIRMED_EVENT_REPORT {
        return Err(Ieee11073Error::NotEventReport);
    }
    if payload.len() - 6 != choice_len {
        return Err(Ieee11073Error::LengthMismatch);
    }
    let body = &payload[6..];

    // EventReportArgumentSimple: obj-handle (2) + event-time (4) +
    // event-type (2) + event-info-length (2) + event-info.
    if body.len() < 10 {
        return Err(Ieee11073Error::TooShort);
    }
    let obj_handle = (body[0] as u16) << 8 | body[1] as u16;
    let event_time = u32::from_be_bytes([body[2], body[3], body[4], body[5]]);
    let event_type = (body[6] as u16) << 8 | body[7] as u16;
    let info_len = (body[8] as usize) << 8 | body[9] as usize;
    if body.len() - 10 != info_len {
        return Err(Ieee11073Error::LengthMismatch);
    }
    let event_info = &body[10..];

    let measurement_count = if event_type == NX_NOTI_SCAN_REPORT_COMPACT {
        // data-req-id (2) + scan-report-no (2) + count (2) +
        // entry-length (2) + entries.
        if event_info.len() < 8 {
            return Err(Ieee11073Error::Malformed);
        }
        let count = (event_info[4] as u16) << 8 | event_info[5] as u16;
        let entry_len = (event_info[6] as usize) << 8 | event_info[7] as usize;
        if entry_len == 0 || 8 + count as usize * entry_len != event_info.len() {
            return Err(Ieee11073Error::LengthMismatch);
        }
        Some(count)
    } else {
        None
    };
    let config_report_id = if event_type == MDC_NOTI_CONFIG {
        // ConfigReport: config-report-id (2) + config-obj-list (not read).
        Some(be16(event_info, 0).ok_or(Ieee11073Error::Malformed)?)
    } else {
        None
    };

    Ok(EventReportInfo {
        invoke_id,
        confirmed: choice == ROIV_CMIP_CONFIRMED_EVENT_REPORT,
        obj_handle,
        event_time,
        event_type,
        event_info_len: info_len as u16,
        measurement_count,
        config_report_id,
    })
}

// ─── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    /// The weighing-scale association request of the 20601 annex, as
    /// remembered (system-id "LNIAGENT", standard configuration 1500).
    const ANNEX_AARQ: [u8; 54] = [
        0xE2, 0x00, 0x00, 0x32, 0x80, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x2A, 0x50, 0x79, 0x00,
        0x26, 0x80, 0x00, 0x00, 0x00, 0x80, 0x00, 0x80, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x80, 0x00, 0x00, 0x00, 0x08, 0x4C, 0x4E, 0x49, 0x41, 0x47, 0x45, 0x4E, 0x54, 0x05,
        0xDC, 0x00, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00,
    ];

    #[test]
    fn annex_aarq_parses() {
        let d = decode_apdu(&ANNEX_AARQ).unwrap();
        assert_eq!(d.choice, ApduChoice::Aarq);
        let info = parse_aarq(d.payload).unwrap();
        assert_eq!(info.assoc_version, ASSOC_VERSION_1);
        assert_eq!(info.data_proto_id, DATA_PROTO_ID_20601);
        assert_eq!(&info.system_id, b"LNIAGENT");
        assert_eq!(info.dev_config_id, 1500);
        assert_eq!(info.data_req_mode_flags, 0x0001);
        assert_eq!(info.encoding_rules, ENCODING_MDER);
    }

    /// The builder emits what the parser accepts - and, for the same
    /// inputs, the annex bytes.
    #[test]
    fn aarq_round_trip() {
        let id = [0xAA, 0xBB, 0xCC, 0xDD, 0x11, 0x22, 0x33, 0x44];
        let apdu = build_aarq(&id, DeviceSpecialization::BloodPressure, 0x0000);
        let d = decode_apdu(&apdu).unwrap();
        assert_eq!(d.choice, ApduChoice::Aarq);
        let info = parse_aarq(d.payload).unwrap();
        assert_eq!(info.system_id, id);
        assert_eq!(info.dev_config_id, NX_CONFIG_COMPACT);

        let apdu = build_aarq(b"LNIAGENT", DeviceSpecialization::WeightScale, 1500);
        assert_eq!(apdu, ANNEX_AARQ);
    }

    #[test]
    fn aare_accepted_layout() {
        let apdu = build_aare(AARE_ACCEPTED, b"NXMANAGR");
        let d = decode_apdu(&apdu).unwrap();
        assert_eq!(d.choice, ApduChoice::Aare);
        assert!(aare_accepted(d.payload));
        assert_eq!(d.payload.len(), 44);
        assert_eq!(d.payload[..6], [0x00, 0x00, 0x50, 0x79, 0x00, 0x26]);
        // protocol-version, MDER, nomenclature, functional units, manager.
        assert_eq!(
            d.payload[6..24],
            [0x80, 0, 0, 0, 0x80, 0, 0x80, 0, 0, 0, 0, 0, 0, 0, 0x80, 0, 0, 0]
        );
        assert_eq!(d.payload[24..26], [0x00, 0x08]);
        assert_eq!(&d.payload[26..34], b"NXMANAGR");
        assert_eq!(d.payload[34..], [0u8; 10]);

        let unknown = build_aare(AARE_ACCEPTED_UNKNOWN_CONFIG, b"NXMANAGR");
        let d = decode_apdu(&unknown).unwrap();
        assert!(aare_accepted(d.payload));
        assert_eq!(d.payload[..2], [0x00, 0x03]);
    }

    #[test]
    fn aare_rejected() {
        let apdu = build_aare_rejected(AARE_REJECTED_PERMANENT);
        let d = decode_apdu(&apdu).unwrap();
        assert!(!aare_accepted(d.payload));
        assert_eq!(d.payload, [0x00, 0x01, 0x00, 0x00, 0x00, 0x00]);
    }

    #[test]
    fn result_and_choice_codes_match_the_reference() {
        assert_eq!(AARE_ACCEPTED_UNKNOWN_CONFIG, 3);
        assert_eq!(AARE_REJECTED_NO_COMMON_PROTOCOL, 4);
        assert_eq!(AARE_REJECTED_NO_COMMON_PARAMETER, 5);
        assert_eq!(AARE_REJECTED_UNSUPPORTED_ASSOC_VERSION, 8);
        assert_eq!(ROIV_CMIP_EVENT_REPORT, 0x0100);
        assert_eq!(ROIV_CMIP_CONFIRMED_EVENT_REPORT, 0x0101);
        assert_eq!(MDC_NOTI_CONFIG, 3356);
        assert_eq!(MDC_NOTI_SCAN_REPORT_FIXED, 3357);
        assert_eq!(MDC_NOTI_SCAN_REPORT_VAR, 3358);
        assert_eq!(MDC_NOTI_SCAN_REPORT_MP_FIXED, 3359);
        assert_eq!(MDC_NOTI_SCAN_REPORT_MP_VAR, 3360);
        assert_eq!(DATA_PROTO_ID_20601, 20601);
        assert_eq!(MDC_TEMP_BODY, 19292);
        assert_eq!(MDC_DIM_MILLI_MOLE_PER_L, 4722);
        assert_eq!(MDC_DIM_MILLI_G_PER_DL, 2130);
        assert_eq!(DeviceSpecialization::PulseOximeter.as_u16(), 4100);
        assert_eq!(DeviceSpecialization::BloodPressure.as_u16(), 4103);
        assert_eq!(DeviceSpecialization::Thermometer.as_u16(), 4104);
        assert_eq!(DeviceSpecialization::WeightScale.as_u16(), 4111);
        assert_eq!(DeviceSpecialization::GlucoseMeter.as_u16(), 4113);
        // The private codes sit in their ranges.
        assert!(NX_NOTI_SCAN_REPORT_COMPACT >= 0xF000);
        assert!((0x4000..=0x7FFF).contains(&NX_CONFIG_COMPACT));
    }

    #[test]
    fn prst_bp_measurements() {
        let meas = [
            Measurement::bp_systolic(120),
            Measurement::bp_diastolic(80),
            Measurement::bp_mean(93),
            Measurement::pulse_rate(72),
        ];
        let apdu = build_prst_measurements(1, &meas);
        let d = decode_apdu(&apdu).unwrap();
        assert_eq!(d.choice, ApduChoice::Prst);
        // The PRST value is an OCTET STRING.
        assert_eq!(
            usize::from(u16::from_be_bytes([d.payload[0], d.payload[1]])),
            d.payload.len() - 2
        );
    }

    #[test]
    fn release_sequence() {
        let rlrq = build_rlrq(0);
        let rlre = build_rlre(0);
        assert_eq!(decode_apdu(&rlrq).unwrap().choice, ApduChoice::Rlrq);
        assert_eq!(decode_apdu(&rlre).unwrap().choice, ApduChoice::Rlre);
    }

    // ── Manager-side parser tests ──────────────────────────────────────────

    fn std_aarq_payload() -> Vec<u8> {
        ANNEX_AARQ[4..].to_vec()
    }

    #[test]
    fn parse_aarq_rejects_version() {
        let mut p = std_aarq_payload();
        p[3] = 0x02; // assoc-version = 0x80000002
        assert_eq!(parse_aarq(&p), Err(Ieee11073Error::UnsupportedVersion));
    }

    #[test]
    fn parse_aarq_rejects_non_20601() {
        let mut p = std_aarq_payload();
        // data-proto-id of the single entry → not 0x5079
        p[8] = 0x12;
        p[9] = 0x34;
        assert_eq!(parse_aarq(&p), Err(Ieee11073Error::UnsupportedProtocol));
    }

    #[test]
    fn parse_aarq_rejects_other_encodings_and_managers() {
        let mut p = std_aarq_payload();
        p[16] = 0x40; // encoding-rules: XER only
        assert_eq!(parse_aarq(&p), Err(Ieee11073Error::UnsupportedEncoding));
        let mut p = std_aarq_payload();
        p[26] = 0x80; // system-type: manager
        p[27] = 0x00;
        assert_eq!(parse_aarq(&p), Err(Ieee11073Error::Malformed));
        let mut p = std_aarq_payload();
        p[31] = 0x07; // system-id length 7
        assert_eq!(parse_aarq(&p), Err(Ieee11073Error::Malformed));
    }

    #[test]
    fn parse_aarq_truncated() {
        assert_eq!(parse_aarq(&[0x80]), Err(Ieee11073Error::TooShort));
        // Every truncation is an error, never a panic.
        let p = std_aarq_payload();
        for cut in 0..p.len() {
            assert!(parse_aarq(&p[..cut]).is_err(), "cut {cut}");
        }
        // A trailing byte the list length does not cover.
        let mut q = p.clone();
        q.push(0);
        assert_eq!(parse_aarq(&q), Err(Ieee11073Error::LengthMismatch));
        // An option list whose length disagrees.
        let mut q = p;
        let n = q.len();
        q[n - 1] = 4;
        assert_eq!(parse_aarq(&q), Err(Ieee11073Error::LengthMismatch));
    }

    #[test]
    fn parse_prst_round_trip() {
        let meas = [
            Measurement::bp_systolic(120),
            Measurement::bp_diastolic(80),
            Measurement::pulse_rate(72),
        ];
        let apdu = build_prst_measurements(7, &meas);
        let d = decode_apdu(&apdu).unwrap();
        let info = parse_prst_event_report(d.payload).unwrap();
        assert_eq!(info.invoke_id, 7);
        assert!(!info.confirmed);
        assert_eq!(info.obj_handle, 0);
        assert_eq!(info.event_type, NX_NOTI_SCAN_REPORT_COMPACT);
        assert_eq!(info.measurement_count, Some(3));
        assert_eq!(info.config_report_id, None);
    }

    /// PRST value for an event report: octet-string length + DataApdu.
    fn prst_value(invoke: u16, choice: u16, handle: u16, event_type: u16, info: &[u8]) -> Vec<u8> {
        let mut ev: Vec<u8> = Vec::new();
        ev.extend_from_slice(&handle.to_be_bytes());
        ev.extend_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF]); // event-time
        ev.extend_from_slice(&event_type.to_be_bytes());
        ev.extend_from_slice(&(info.len() as u16).to_be_bytes());
        ev.extend_from_slice(info);
        let mut p: Vec<u8> = Vec::new();
        p.extend_from_slice(&((ev.len() + 6) as u16).to_be_bytes());
        p.extend_from_slice(&invoke.to_be_bytes());
        p.extend_from_slice(&choice.to_be_bytes());
        p.extend_from_slice(&(ev.len() as u16).to_be_bytes());
        p.extend_from_slice(&ev);
        p
    }

    #[test]
    fn parse_prst_confirmed() {
        // A confirmed compact report: DataApdu choice 0x0101.
        let mut scan: Vec<u8> = Vec::new();
        scan.extend_from_slice(&[0x00, 0x00, 0x00, 0x00]); // data-req-id, scan-report-no
        scan.extend_from_slice(&[0x00, 0x01]); // count = 1
        scan.extend_from_slice(&[0x00, 0x0A]); // entry length = 10
        scan.extend_from_slice(&[0; 10]); // one opaque entry
        let p = prst_value(
            42,
            ROIV_CMIP_CONFIRMED_EVENT_REPORT,
            1,
            NX_NOTI_SCAN_REPORT_COMPACT,
            &scan,
        );
        let info = parse_prst_event_report(&p).unwrap();
        assert!(info.confirmed);
        assert_eq!(info.invoke_id, 42);
        assert_eq!(info.obj_handle, 1);
        assert_eq!(info.measurement_count, Some(1));
        assert_eq!(PRST_EVENT_INFO_OFFSET, p.len() - scan.len());
    }

    #[test]
    fn parse_prst_not_event_report() {
        // roiv-cmip-get (0x0103) is a legal DataApdu but not an event report.
        let p = [0x00, 0x06, 0x00, 0x01, 0x01, 0x03, 0x00, 0x00];
        assert_eq!(
            parse_prst_event_report(&p),
            Err(Ieee11073Error::NotEventReport)
        );
    }

    #[test]
    fn parse_prst_checks_the_octet_string_length() {
        let mut p = prst_value(1, ROIV_CMIP_EVENT_REPORT, 0, MDC_NOTI_SCAN_REPORT_VAR, &[]);
        assert!(parse_prst_event_report(&p).is_ok());
        p[1] += 1;
        assert_eq!(
            parse_prst_event_report(&p),
            Err(Ieee11073Error::LengthMismatch)
        );
    }

    #[test]
    fn parse_prst_malformed_scan() {
        // Compact report whose count*entry_len overruns the info blob.
        let mut scan: Vec<u8> = Vec::new();
        scan.extend_from_slice(&[0x00, 0x00, 0x00, 0x00]);
        scan.extend_from_slice(&[0x00, 0x05]); // count = 5
        scan.extend_from_slice(&[0x00, 0x0A]); // entry length = 10 → needs 58 B
        scan.extend_from_slice(&[0; 10]); // only 10 B follow
        let p = prst_value(
            1,
            ROIV_CMIP_EVENT_REPORT,
            0,
            NX_NOTI_SCAN_REPORT_COMPACT,
            &scan,
        );
        assert_eq!(
            parse_prst_event_report(&p),
            Err(Ieee11073Error::LengthMismatch)
        );
    }

    #[test]
    fn parse_prst_config_report_yields_its_id() {
        // A configuration report parses header-only: the id, no count
        // (the object list is not decoded).
        let p = prst_value(
            1,
            ROIV_CMIP_CONFIRMED_EVENT_REPORT,
            0,
            MDC_NOTI_CONFIG,
            &[0x40, 0x00, 0x00, 0x00, 0x00, 0x00],
        );
        let info = parse_prst_event_report(&p).unwrap();
        assert_eq!(info.measurement_count, None);
        assert_eq!(info.config_report_id, Some(0x4000));
        assert_eq!(info.event_info_len, 6);
        // Too short to hold the id.
        let p = prst_value(1, ROIV_CMIP_EVENT_REPORT, 0, MDC_NOTI_CONFIG, &[0x40]);
        assert_eq!(parse_prst_event_report(&p), Err(Ieee11073Error::Malformed));
    }

    #[test]
    fn rors_echoes_invoke_id() {
        let apdu =
            build_rors_confirmed_event_report(42, 1, 0xFFFF_FFFF, MDC_NOTI_SCAN_REPORT_FIXED);
        let d = decode_apdu(&apdu).unwrap();
        assert_eq!(d.choice, ApduChoice::Prst);
        assert_eq!(d.payload[2..4], [0x00, 0x2A]); // invoke-id
        assert_eq!(
            d.payload[4..6],
            RORS_CMIP_CONFIRMED_EVENT_REPORT.to_be_bytes()
        );
    }

    #[test]
    fn rors_config_report_carries_the_config_result() {
        let apdu = build_rors_config_report(9, 0, 0, 0x4000, CONFIG_UNSUPPORTED);
        let d = decode_apdu(&apdu).unwrap();
        assert_eq!(
            d.payload,
            [
                0x00, 0x14, // octet-string length = 20
                0x00, 0x09, // invoke-id
                0x02, 0x01, // rors-cmip-confirmed-event-report
                0x00, 0x0E, // length = 14
                0x00, 0x00, // obj-handle (MDS)
                0x00, 0x00, 0x00, 0x00, // currentTime
                0x0D, 0x1C, // MDC_NOTI_CONFIG
                0x00, 0x04, // event-reply-info length
                0x40, 0x00, // config-report-id
                0x00, 0x01, // unsupported-config
            ]
        );
    }

    #[test]
    fn aare_rejected_codes() {
        let apdu = build_aare_rejected(AARE_REJECTED_NO_COMMON_PROTOCOL);
        let d = decode_apdu(&apdu).unwrap();
        assert_eq!(d.choice, ApduChoice::Aare);
        assert!(!aare_accepted(d.payload));
        assert_eq!(
            d.payload[0..2],
            AARE_REJECTED_NO_COMMON_PROTOCOL.to_be_bytes()
        );
    }

    #[test]
    fn abrt_round_trip() {
        let apdu = build_abrt(ABRT_REASON_UNDEFINED);
        let d = decode_apdu(&apdu).unwrap();
        assert_eq!(d.choice, ApduChoice::Abrt);
    }
}
