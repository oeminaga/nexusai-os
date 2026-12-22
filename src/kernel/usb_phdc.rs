//! USB Personal Healthcare Device Class (PHDC 1.0, interface class 0x0F),
//! part 1 (2026-12-12): recognising a PHDC function and framing ISO/IEEE
//! 11073-20601 APDUs for its bulk pipes.
//!
//! Pure leaf, same contract as `usb_cdc_acm.rs`: no USB stack, no I/O,
//! `core` only, host-tested, and every byte it reads comes from an
//! UNTRUSTED device (bounded walks, checked slicing, no panics).
//!
//! NO DATA PATH EXISTS.  A PHDC host session needs a bulk OUT and a bulk IN
//! pipe on a generic class interface.  `drivers/usb_xhci.rs` has a bulk IN
//! endpoint context only for the one UVC video ring, no bulk OUT endpoint
//! context or transfer ring at all, and no way for a class driver other
//! than HID / UVC to claim an interface; EHCI says "no bulk" in its header.
//! Until that glue exists this leaf only tells the operator what is plugged
//! in, and is ready to carry APDUs into the same 20601 code the TLS
//! listener uses (`ieee11073::decode_apdu`, `ieee11073_obs`).
//!
//! Written from the PHDC 1.0 specification text without a device or a USB-IF
//! test suite to check against: descriptor type 0x30 for the 11073 function
//! extension, the 16-byte preamble signature and the class requests are
//! unverified on hardware.
#![allow(dead_code)]

const CLASS_PHDC: u8 = 0x0F;
const DESC_INTERFACE: u8 = 0x04;
const DESC_ENDPOINT: u8 = 0x05;
/// PHDC class function descriptor.
const DESC_PHDC_FUNCTION: u8 = 0x20;
/// PHDC `QoS` descriptor (follows the endpoint it describes).
const DESC_PHDC_QOS: u8 = 0x21;
/// PHDC metadata descriptor (opaque; counted, never interpreted).
const DESC_PHDC_METADATA: u8 = 0x22;
/// PHDC 11073-20601 function extension descriptor.
const DESC_PHDC_11073_EXT: u8 = 0x30;
const EP_XFER_MASK: u8 = 0x03;
const EP_BULK: u8 = 0x02;
const EP_INTERRUPT: u8 = 0x03;

/// `bPHDCDataCode`: vendor-defined data.
pub const DATA_CODE_VENDOR: u8 = 0x01;
/// `bPHDCDataCode`: ISO/IEEE 11073-20601 APDUs.
pub const DATA_CODE_11073_20601: u8 = 0x02;
/// `bmCapability` bit 0: the device can send the metadata message preamble.
const CAP_METADATA_PREAMBLE: u8 = 0x01;

/// Device specialization codes kept from the function extension descriptor.
pub const MAX_SPECS: usize = 8;

/// One endpoint of a PHDC function.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pipe {
    /// Endpoint address (bit 7 set = IN).
    pub addr: u8,
    pub mps: u16,
    /// `bmLatencyReliability` from the endpoint's `QoS` descriptor, 0 when
    /// the device gave none.
    pub qos: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PhdcInfo {
    pub iface: u8,
    /// `bPHDCDataCode` (`DATA_CODE_*`).
    pub data_code: u8,
    /// The device can send the metadata message preamble.
    pub metadata_preamble: bool,
    pub bulk_out: Pipe,
    pub bulk_in: Pipe,
    /// Optional interrupt IN pipe (low-latency data).
    pub intr_in: Option<Pipe>,
    specs: [u16; MAX_SPECS],
    nspecs: usize,
    /// Metadata descriptors seen (their content is opaque).
    pub metadata_descs: u8,
}

impl PhdcInfo {
    /// The function carries 11073-20601 APDUs (the only data code the
    /// manager could ever speak).
    pub fn is_20601(&self) -> bool {
        self.data_code == DATA_CODE_11073_20601
    }
    /// 11073-104xx specialization codes the device declares (e.g. 0x1004
    /// pulse oximeter, 0x1007 blood pressure); at most `MAX_SPECS`.
    pub fn specializations(&self) -> &[u16] {
        self.specs.get(..self.nspecs).unwrap_or(&[])
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Probe {
    Phdc(PhdcInfo),
    NotPhdc,
}

/// Name of a declared specialization, for the operator.  The descriptor
/// carries the 104xx number in hexadecimal digits (0x1004 = 11073-10404).
pub fn specialization_name(code: u16) -> &'static str {
    match code {
        0x1004 => "pulse oximeter",
        0x1006 => "basic ECG",
        0x1007 => "blood pressure monitor",
        0x1008 => "thermometer",
        0x1015 => "weighing scale",
        0x1017 => "glucose meter",
        0x1018 => "INR monitor",
        0x1020 => "body composition analyzer",
        0x1021 => "peak flow monitor",
        0x1041 => "cardiovascular fitness",
        0x1042 => "strength fitness",
        0x1071 => "activity hub",
        0x1072 => "medication monitor",
        _ => "other",
    }
}

/// Which endpoint the next `QoS` descriptor belongs to.
#[derive(Clone, Copy, PartialEq)]
enum Last {
    None,
    Out,
    In,
    Intr,
}

/// Find the first complete PHDC function (alternate setting 0) in a
/// configuration descriptor (the whole `wTotalLength` blob).  Complete =
/// class function descriptor + bulk OUT + bulk IN.  A malformed descriptor
/// stops the walk; what was complete before it still counts.
pub fn probe(cfg: &[u8]) -> Probe {
    let mut cur: Option<Work> = None;
    let mut at = 0usize;
    while let Some(hdr) = cfg.get(at..at + 2) {
        let len = usize::from(hdr[0]);
        if len < 2 {
            break;
        }
        let Some(d) = cfg.get(at..at + len) else {
            break;
        };
        at += len;
        if d[1] == DESC_INTERFACE {
            if let Some(done) = cur.take().and_then(Work::finish) {
                return Probe::Phdc(done);
            }
            // bInterfaceNumber, bAlternateSetting, bInterfaceClass
            if let (Some(&num), Some(&alt), Some(&class)) = (d.get(2), d.get(3), d.get(5)) {
                if class == CLASS_PHDC && alt == 0 {
                    cur = Some(Work::new(num));
                }
            }
            continue;
        }
        if let Some(w) = cur.as_mut() {
            w.descriptor(d);
        }
    }
    match cur.and_then(Work::finish) {
        Some(i) => Probe::Phdc(i),
        None => Probe::NotPhdc,
    }
}

struct Work {
    iface: u8,
    func: Option<(u8, u8)>,
    out: Option<Pipe>,
    inp: Option<Pipe>,
    intr: Option<Pipe>,
    last: Last,
    specs: [u16; MAX_SPECS],
    nspecs: usize,
    metadata_descs: u8,
}

impl Work {
    fn new(iface: u8) -> Self {
        Work {
            iface,
            func: None,
            out: None,
            inp: None,
            intr: None,
            last: Last::None,
            specs: [0; MAX_SPECS],
            nspecs: 0,
            metadata_descs: 0,
        }
    }

    fn descriptor(&mut self, d: &[u8]) {
        match d.get(1).copied() {
            Some(DESC_PHDC_FUNCTION) => {
                // bLength 4: bPHDCDataCode, bmCapability.
                if let (Some(&code), Some(&cap)) = (d.get(2), d.get(3)) {
                    if self.func.is_none() {
                        self.func = Some((code, cap));
                    }
                }
            }
            Some(DESC_PHDC_11073_EXT) => {
                // bReserved, bNumDevSpecs, wDevSpecializations[] (LE).
                let n = usize::from(d.get(3).copied().unwrap_or(0));
                for i in 0..n {
                    let Some(w) = d.get(4 + 2 * i..6 + 2 * i) else {
                        break; // the count lied about the length
                    };
                    let Some(slot) = self.specs.get_mut(self.nspecs) else {
                        break;
                    };
                    *slot = u16::from_le_bytes([w[0], w[1]]);
                    self.nspecs += 1;
                }
            }
            Some(DESC_ENDPOINT) => {
                let (Some(&addr), Some(&attr), Some(&lo), Some(&hi)) =
                    (d.get(2), d.get(3), d.get(4), d.get(5))
                else {
                    return;
                };
                let p = Pipe {
                    addr,
                    mps: u16::from_le_bytes([lo, hi]) & 0x07FF,
                    qos: 0,
                };
                let is_in = addr & 0x80 != 0;
                self.last = Last::None;
                if p.mps == 0 {
                    return;
                }
                match attr & EP_XFER_MASK {
                    EP_BULK if is_in && self.inp.is_none() => {
                        self.inp = Some(p);
                        self.last = Last::In;
                    }
                    EP_BULK if !is_in && self.out.is_none() => {
                        self.out = Some(p);
                        self.last = Last::Out;
                    }
                    EP_INTERRUPT if is_in && self.intr.is_none() => {
                        self.intr = Some(p);
                        self.last = Last::Intr;
                    }
                    _ => {}
                }
            }
            Some(DESC_PHDC_QOS) => {
                // bLength 4: bQoSEncodingVersion (1), bmLatencyReliability.
                let (Some(&ver), Some(&bits)) = (d.get(2), d.get(3)) else {
                    return;
                };
                if ver != QOS_ENCODING_VERSION {
                    return;
                }
                let pipe = match self.last {
                    Last::Out => self.out.as_mut(),
                    Last::In => self.inp.as_mut(),
                    Last::Intr => self.intr.as_mut(),
                    Last::None => None,
                };
                if let Some(p) = pipe {
                    p.qos = bits;
                }
            }
            Some(DESC_PHDC_METADATA) => {
                self.metadata_descs = self.metadata_descs.saturating_add(1);
            }
            _ => {}
        }
    }

    fn finish(self) -> Option<PhdcInfo> {
        let (data_code, cap) = self.func?;
        Some(PhdcInfo {
            iface: self.iface,
            data_code,
            metadata_preamble: cap & CAP_METADATA_PREAMBLE != 0,
            bulk_out: self.out?,
            bulk_in: self.inp?,
            intr_in: self.intr,
            specs: self.specs,
            nspecs: self.nspecs,
            metadata_descs: self.metadata_descs,
        })
    }
}

// ── Class requests ──────────────────────────────────────────────────────────

/// An 8-byte SETUP packet.
pub type Setup = [u8; 8];

const QOS_ENCODING_VERSION: u8 = 0x01;
/// Feature selector `FEATURE_PHDC_METADATA`.
const FEATURE_PHDC_METADATA: u8 = 0x01;

/// `SET_FEATURE(FEATURE_PHDC_METADATA)`: ask the device to send the metadata
/// message preamble.  Only legal when `PhdcInfo::metadata_preamble`.
pub fn set_metadata_feature(iface: u8) -> Setup {
    [
        0x21,
        0x03,
        FEATURE_PHDC_METADATA,
        QOS_ENCODING_VERSION,
        iface,
        0,
        0,
        0,
    ]
}

/// `CLEAR_FEATURE(FEATURE_PHDC_METADATA)`.
pub fn clear_metadata_feature(iface: u8) -> Setup {
    [
        0x21,
        0x01,
        FEATURE_PHDC_METADATA,
        QOS_ENCODING_VERSION,
        iface,
        0,
        0,
        0,
    ]
}

/// `GET_STATUS` (class, interface): two bytes, a bitmap of the endpoints that
/// hold data.
pub fn get_status(iface: u8) -> Setup {
    [0xA1, 0x00, 0, 0, iface, 0, 2, 0]
}

// ── Framing on the bulk pipes ───────────────────────────────────────────────
//
// A 20601 APDU travels as is: `choice (2) | length (2) | payload`, the same
// self-delimiting form the TLS binding carries, so one reassembly rule
// serves both.  With the metadata feature set, the device may put a
// metadata message preamble in front of a group of transfers.

/// `aSignature` of the metadata message preamble.
pub const PREAMBLE_SIGNATURE: &[u8; 16] = b"PhdcQoSSignature";
/// Signature + bNumTransfers + bQoSEncodingVersion + bmLatencyReliability +
/// bOpaqueDataSize.
pub const PREAMBLE_FIXED_LEN: usize = 20;
/// Largest APDU: header + a 16-bit length.
pub const APDU_MAX: usize = 4 + 0xFFFF;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Preamble<'a> {
    /// Transfers this preamble applies to.
    pub num_transfers: u8,
    pub qos: u8,
    pub opaque: &'a [u8],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameError {
    /// A preamble with a `QoS` encoding version other than 1, zero transfers,
    /// or more than one `QoS` bit.
    BadPreamble,
    /// The bytes are not a 20601 APDU (unknown choice tag).
    NotApdu,
    /// Output buffer too small / APDU or opaque data too long.
    TooLarge,
}

/// One step of deframing the bytes received so far.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Frame<'a> {
    /// Not enough bytes yet: read more.
    Need,
    /// A metadata message preamble; drop `consumed` bytes and continue.
    Preamble { pre: Preamble<'a>, consumed: usize },
    /// One whole APDU (header included), ready for
    /// `ieee11073::decode_apdu`; drop `consumed` bytes and continue.
    Apdu { apdu: &'a [u8], consumed: usize },
}

/// Take the next item off the front of `buf` (bytes received on the bulk IN
/// pipe, in order).  `metadata` = the host set the metadata feature; when it
/// did not, a leading signature is not looked for, so APDU bytes can never
/// be mistaken for one.
///
/// 20601 choice tags are 0xE2..=0xE7 in the first byte and the signature
/// starts with 'P' (0x50), so the two cannot be confused.
pub fn next_frame(buf: &[u8], metadata: bool) -> Result<Frame<'_>, FrameError> {
    let Some(&first) = buf.first() else {
        return Ok(Frame::Need);
    };
    if metadata && first == PREAMBLE_SIGNATURE[0] {
        let have = buf.len().min(PREAMBLE_SIGNATURE.len());
        if buf.get(..have) != PREAMBLE_SIGNATURE.get(..have) {
            return Err(FrameError::NotApdu);
        }
        let Some(fixed) = buf.get(..PREAMBLE_FIXED_LEN) else {
            return Ok(Frame::Need);
        };
        let (num_transfers, ver, qos, opaque_len) =
            (fixed[16], fixed[17], fixed[18], usize::from(fixed[19]));
        // Exactly one latency/reliability bin applies to a message.
        if ver != QOS_ENCODING_VERSION || num_transfers == 0 || qos.count_ones() != 1 {
            return Err(FrameError::BadPreamble);
        }
        let end = PREAMBLE_FIXED_LEN + opaque_len;
        let Some(opaque) = buf.get(PREAMBLE_FIXED_LEN..end) else {
            return Ok(Frame::Need);
        };
        return Ok(Frame::Preamble {
            pre: Preamble {
                num_transfers,
                qos,
                opaque,
            },
            consumed: end,
        });
    }
    if !(0xE2..=0xE7).contains(&first) {
        return Err(FrameError::NotApdu);
    }
    let Some(hdr) = buf.get(..4) else {
        return Ok(Frame::Need);
    };
    if hdr[1] != 0 {
        return Err(FrameError::NotApdu);
    }
    let end = 4 + usize::from(u16::from_be_bytes([hdr[2], hdr[3]]));
    match buf.get(..end) {
        Some(apdu) => Ok(Frame::Apdu {
            apdu,
            consumed: end,
        }),
        None => Ok(Frame::Need),
    }
}

/// Write a metadata message preamble into `out`; returns its length.  The
/// host sends one only when it wants to tag the transfers that follow.
pub fn write_preamble(
    num_transfers: u8,
    qos: u8,
    opaque: &[u8],
    out: &mut [u8],
) -> Result<usize, FrameError> {
    if num_transfers == 0 || qos.count_ones() != 1 {
        return Err(FrameError::BadPreamble);
    }
    let olen = u8::try_from(opaque.len()).map_err(|_| FrameError::TooLarge)?;
    let total = PREAMBLE_FIXED_LEN + opaque.len();
    let dst = out.get_mut(..total).ok_or(FrameError::TooLarge)?;
    let (sig, rest) = dst.split_at_mut(PREAMBLE_SIGNATURE.len());
    sig.copy_from_slice(PREAMBLE_SIGNATURE);
    let (fixed, tail) = rest.split_at_mut(4);
    fixed.copy_from_slice(&[num_transfers, QOS_ENCODING_VERSION, qos, olen]);
    tail.copy_from_slice(opaque);
    Ok(total)
}

/// Check that `apdu` is one whole 20601 APDU a bulk OUT transfer may carry
/// (the APDU is the transfer; nothing is added), and say whether the
/// transfer must be closed with a zero-length packet: a transfer that is an
/// exact multiple of the endpoint's packet size has no short packet to end
/// it.
pub fn out_transfer(apdu: &[u8], mps_out: u16) -> Result<bool, FrameError> {
    match next_frame(apdu, false)? {
        Frame::Apdu { consumed, .. } if consumed == apdu.len() => {
            Ok(mps_out != 0 && apdu.len().is_multiple_of(usize::from(mps_out)))
        }
        _ => Err(FrameError::NotApdu),
    }
}
