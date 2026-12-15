//! Shared test support: a fixture table with adjustable limits (the real
//! catalog has no hard bounds yet), a reference `Platform`, and RAM storage.
#![allow(dead_code)]

use hmac::{Hmac, Mac};
use nxsafe_link::auth::Platform;
use nxsafe_link::table::*;
use sha2::Sha256;

pub const ECG: u16 = 0;
pub const HR: u16 = 1;
pub const SPO2: u16 = 2;
pub const RESP: u16 = 3;
pub const RR: u16 = 4;
pub const NIBP: u16 = 5;
pub const TEMP: u16 = 6;
pub const NONE: u8 = 0xFF;

const fn fixed(lo: i32, hi: i32) -> HardBounds {
    HardBounds {
        lo_min_x10: lo,
        lo_max_x10: lo,
        hi_min_x10: hi,
        hi_max_x10: hi,
        can_disable: false,
    }
}

const fn wave(id: &'static str, rate_hz: u16) -> SignalDef {
    SignalDef {
        id,
        kind: Kind::Wave,
        label: id,
        unit: "mV",
        digits: 0,
        rate_hz,
        quantity: 0xFF,
        stale_ms: 3000,
        parts: &[],
        limits: &[],
    }
}

static SIGNALS: [SignalDef; 7] = [
    wave("ecg", 250),
    SignalDef {
        id: "hr",
        kind: Kind::Numeric,
        label: "HR",
        unit: "bpm",
        digits: 0,
        rate_hz: 0,
        quantity: 0xFF,
        stale_ms: 3000,
        parts: &[],
        limits: &[LimitDef {
            part: 0xFF,
            prio: Priority::Medium,
            lo_x10: Some(500),
            hi_x10: Some(1200),
            hard: HardBounds {
                lo_min_x10: 300,
                lo_max_x10: 600,
                hi_min_x10: 1000,
                hi_max_x10: 2000,
                can_disable: false,
            },
        }],
    },
    SignalDef {
        id: "spo2",
        kind: Kind::Numeric,
        label: "SpO2",
        unit: "%",
        digits: 0,
        rate_hz: 0,
        quantity: 0xFF,
        stale_ms: 3000,
        parts: &[],
        limits: &[
            LimitDef {
                part: 0xFF,
                prio: Priority::Medium,
                lo_x10: Some(900),
                hi_x10: None,
                hard: HardBounds {
                    lo_min_x10: 850,
                    lo_max_x10: 950,
                    hi_min_x10: 0,
                    hi_max_x10: 0,
                    can_disable: true,
                },
            },
            LimitDef {
                part: 0xFF,
                prio: Priority::High,
                lo_x10: Some(850),
                hi_x10: None,
                hard: fixed(850, 0),
            },
        ],
    },
    wave("resp", 25),
    SignalDef {
        id: "rr",
        kind: Kind::Numeric,
        label: "RR",
        unit: "rpm",
        digits: 0,
        rate_hz: 0,
        quantity: 0xFF,
        stale_ms: 3000,
        parts: &[],
        limits: &[LimitDef {
            part: 0xFF,
            prio: Priority::Medium,
            lo_x10: Some(80),
            hi_x10: Some(250),
            hard: fixed(80, 250),
        }],
    },
    SignalDef {
        id: "nibp",
        kind: Kind::Group,
        label: "NIBP",
        unit: "mmHg",
        digits: 0,
        rate_hz: 0,
        quantity: 0,
        stale_ms: 600_000,
        parts: &["sys", "dia", "map"],
        limits: &[
            LimitDef {
                part: 0,
                prio: Priority::Medium,
                lo_x10: Some(900),
                hi_x10: Some(1600),
                hard: HardBounds {
                    lo_min_x10: 700,
                    lo_max_x10: 1000,
                    hi_min_x10: 1400,
                    hi_max_x10: 2000,
                    can_disable: false,
                },
            },
            LimitDef {
                part: 2,
                prio: Priority::Medium,
                lo_x10: Some(650),
                hi_x10: Some(1100),
                hard: fixed(650, 1100),
            },
        ],
    },
    SignalDef {
        id: "temp",
        kind: Kind::Numeric,
        label: "Temp",
        unit: "\u{b0}C",
        digits: 1,
        rate_hz: 0,
        quantity: 1,
        stale_ms: 3000,
        parts: &[],
        limits: &[LimitDef {
            part: 0xFF,
            prio: Priority::Medium,
            lo_x10: Some(360),
            hi_x10: Some(380),
            hard: HardBounds {
                lo_min_x10: 340,
                lo_max_x10: 380, // overlaps the high side's range on purpose
                hi_min_x10: 375,
                hi_max_x10: 400,
                can_disable: false,
            },
        }],
    },
];

static QUANTITIES: [QuantityDef; 2] = [
    QuantityDef {
        name: "pressure",
        base: "mmHg",
        alts: &[AltDef {
            label: "kPa",
            num: 133_322,
            den: 1_000_000,
            add_x10: 0,
            digits: 1,
        }],
    },
    QuantityDef {
        name: "temperature",
        base: "\u{b0}C",
        alts: &[AltDef {
            label: "\u{b0}F",
            num: 9,
            den: 5,
            add_x10: 320,
            digits: 1,
        }],
    },
];

const fn tech(code: u16, prio: Priority, text: &'static str) -> TechDef {
    TechDef { code, prio, text }
}

static TECH: [TechDef; 13] = [
    tech(1, Priority::Medium, "LEADS OFF"),
    tech(2, Priority::Low, "SENSOR OFF"),
    tech(3, Priority::Low, "LOW PERFUSION"),
    tech(4, Priority::Low, "MODULE FAULT"),
    tech(5, Priority::Low, "BATTERY LOW"),
    tech(6, Priority::Low, "ON BATTERY"),
    tech(7, Priority::High, "EQUIPMENT FAILURE"),
    tech(8, Priority::Low, "SPEAKER FAILURE"),
    tech(9, Priority::Low, "TABLE MISMATCH"),
    tech(10, Priority::Low, "LINK ERRORS"),
    tech(11, Priority::Medium, "DISPLAY FAILURE"),
    tech(12, Priority::Low, "NO DATA"),
    tech(13, Priority::Low, "SETTINGS RESET"),
];

static REQUIRED: [u16; 4] = [HR, SPO2, NIBP, RR];

const fn clinical(limit_delay_ms: u32) -> Clinical {
    Clinical {
        signoff: false,
        asystole_ms: 4000,
        apnea_ms: 20_000,
        limit_delay_ms,
        pause_duration_s: 120,
        confirm_timeout_s: 30,
        ap_reset_after_ms: 10_000,
        host_boot_grace_ms: 30_000,
        max_ap_resets: 3,
        min_alarm_slots: 3,
        latch_high: true,
        beat_source: ECG,
        breath_source: RESP,
        required_numerics: &REQUIRED,
        asystole_prio: Priority::High,
        asystole_text: "ASYSTOLE",
        apnea_prio: Priority::High,
        apnea_text: "APNEA",
        tech: &TECH,
    }
}

/// The fixture: real clinical values, adjustable limits.
pub static FIXTURE: Table = Table {
    signals: &SIGNALS,
    quantities: &QUANTITIES,
    clinical: clinical(0),
    digest: [0xF1; 32],
};

/// The same with a 5 s limit-alarm delay.
pub static FIXTURE_DELAY: Table = Table {
    signals: &SIGNALS,
    quantities: &QUANTITIES,
    clinical: clinical(5000),
    digest: [0xF2; 32],
};

#[derive(Clone)]
pub struct TestPlatform {
    pub next_nonce: [u8; 16],
}

impl Platform for TestPlatform {
    fn hmac_sha256(&self, key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
        let mut mac = Hmac::<Sha256>::new_from_slice(key).unwrap();
        for part in parts {
            mac.update(part);
        }
        mac.finalize().into_bytes().into()
    }
    fn nonce(&mut self) -> [u8; 16] {
        let nonce = self.next_nonce;
        self.next_nonce[0] = self.next_nonce[0].wrapping_add(1);
        nonce
    }
}

/// RAM storage.  `cut_at` makes the next slot write stop after that many
/// bytes, like a power cut.
#[derive(Clone)]
pub struct MemStorage {
    pub slots: [[u8; nxsafe_core::storage::SLOT_LEN]; 2],
    pub log: Vec<[u8; nxsafe_core::storage::LOG_REC_LEN]>,
    pub cut_at: Option<usize>,
    /// Writes are silently dropped (a failing memory).
    pub fail_writes: bool,
    pub writes: Vec<u8>,
}

impl MemStorage {
    pub fn blank() -> MemStorage {
        MemStorage {
            slots: [[0xFF; nxsafe_core::storage::SLOT_LEN]; 2],
            log: Vec::new(),
            cut_at: None,
            fail_writes: false,
            writes: Vec::new(),
        }
    }
}

impl nxsafe_core::storage::Storage for MemStorage {
    fn read_slot(&mut self, slot: u8, out: &mut [u8; nxsafe_core::storage::SLOT_LEN]) -> bool {
        match self.slots.get(usize::from(slot)) {
            Some(s) => {
                *out = *s;
                true
            }
            None => false,
        }
    }
    fn write_slot(&mut self, slot: u8, data: &[u8; nxsafe_core::storage::SLOT_LEN]) {
        self.writes.push(slot);
        if self.fail_writes {
            return;
        }
        let n = self.cut_at.take().unwrap_or(data.len());
        self.slots[usize::from(slot)][..n].copy_from_slice(&data[..n]);
    }
    fn append_log(&mut self, rec: &[u8; nxsafe_core::storage::LOG_REC_LEN]) {
        self.log.push(*rec);
    }
}
