//! Emulated NXSS sensor (2026-11-30, sensor sources): a pulse oximeter that
//! speaks the sensor side of `nxss_proto`.
//!
//! Pure and deterministic.  It is the loopback "sensor" of the QEMU test and
//! the host tests, and the worked example a vendor's firmware follows (the
//! same five messages, the same rules: a self-description, values only while
//! measuring, `STATUS` when the finger is off).  It is NOT a physiological
//! simulator: the numbers are constants and a triangle wave, so nobody can
//! mistake its output for a plausible patient.
#![allow(dead_code)]

use super::nxss_proto::{
    encode, ChanKind, Channel, Deframer, Descriptor, MsgType, SampleFmt, StatusCode, VERSION,
};
use alloc::vec::Vec;

/// Channel numbers of the emulated oximeter.
pub const CH_SPO2: u8 = 0;
pub const CH_PR: u8 = 1;
pub const CH_PLETH: u8 = 2;
/// Pleth: 100 Hz, sent in 100 ms batches.
const PLETH_HZ: u32 = 100;
const BATCH_MS: u32 = 100;

pub struct Emu {
    de: Deframer,
    streaming: bool,
    contact: bool,
    seq: u8,
    /// Sensor clock of the last batch / last numerics.
    last_batch: Option<u32>,
    last_numeric: Option<u32>,
    sample_no: u32,
    pub spo2: i16,
    pub pr: i16,
}

impl Default for Emu {
    fn default() -> Self {
        Self::new()
    }
}

impl Emu {
    pub fn new() -> Emu {
        Emu {
            de: Deframer::new(),
            streaming: false,
            contact: true,
            seq: 0,
            last_batch: None,
            last_numeric: None,
            sample_no: 0,
            spo2: 97,
            pr: 72,
        }
    }

    pub fn descriptor() -> Descriptor {
        let ch = |channel, id: &str, kind, unit: &str, scale_exp, rate_hz| Channel {
            channel,
            id: id.into(),
            kind,
            unit: unit.into(),
            scale_exp,
            rate_hz,
            sample: SampleFmt::I16,
        };
        Descriptor {
            version: VERSION,
            vendor: "NexusAI".into(),
            model: "NXSS emulator".into(),
            serial: "EMU-0001".into(),
            firmware: "1".into(),
            channels: alloc::vec![
                ch(CH_SPO2, "spo2", ChanKind::Numeric, "%", 0, 0),
                ch(CH_PR, "pr", ChanKind::Numeric, "bpm", 0, 0),
                // Raw in 1/1000 of the catalog's 0..1 range.
                ch(CH_PLETH, "pleth", ChanKind::Wave, "a.u.", -3, 100),
            ],
        }
    }

    fn send(&mut self, ty: MsgType, payload: &[u8], tx: &mut Vec<u8>) {
        let _ = encode(ty, self.seq, payload, tx);
        self.seq = self.seq.wrapping_add(1);
    }

    fn status(&mut self, channel: u8, code: StatusCode, tx: &mut Vec<u8>) {
        let c = code.as_u8();
        self.send(MsgType::Status, &[channel, c], tx);
    }

    fn status_all(&mut self, code: StatusCode, tx: &mut Vec<u8>) {
        for ch in [CH_SPO2, CH_PR, CH_PLETH] {
            self.status(ch, code, tx);
        }
    }

    /// Finger on / off.  Off: `STATUS no contact` for every channel and no
    /// more values until contact returns.
    pub fn set_contact(&mut self, on: bool, tx: &mut Vec<u8>) {
        if on == self.contact {
            return;
        }
        self.contact = on;
        if self.streaming {
            self.status_all(
                if on {
                    StatusCode::Ok
                } else {
                    StatusCode::NoContact
                },
                tx,
            );
        }
    }

    /// Bytes from the host.
    pub fn on_bytes(&mut self, bytes: &[u8], tx: &mut Vec<u8>) {
        let mut de = core::mem::take(&mut self.de);
        de.feed(bytes, |ty, _seq, payload| match ty {
            MsgType::Hello => {
                // A host speaking another version gets no answer.
                if payload == [VERSION] {
                    self.streaming = false;
                    if let Some(d) = Emu::descriptor().encode() {
                        self.send(MsgType::Descriptor, &d, tx);
                    }
                }
            }
            MsgType::Start => {
                self.streaming = true;
                self.last_batch = None;
                self.last_numeric = None;
                let code = if self.contact {
                    StatusCode::Ok
                } else {
                    StatusCode::NoContact
                };
                self.status_all(code, tx);
            }
            MsgType::Stop => self.streaming = false,
            _ => {}
        });
        self.de = de;
    }

    /// Triangle wave 0..1000 with a 1 s period: obviously synthetic.
    fn pleth_sample(n: u32) -> i16 {
        let p = n % PLETH_HZ;
        let half = PLETH_HZ / 2;
        let up = if p < half { p } else { PLETH_HZ - p };
        i16::try_from(up * 1000 / half).unwrap_or(0)
    }

    fn data(&mut self, channel: u8, now_ms: u32, samples: &[i16], tx: &mut Vec<u8>) {
        let mut p = Vec::with_capacity(7 + samples.len() * 2);
        p.push(channel);
        p.extend_from_slice(&now_ms.to_le_bytes());
        p.extend_from_slice(&u16::try_from(samples.len()).unwrap_or(0).to_le_bytes());
        for s in samples {
            p.extend_from_slice(&s.to_le_bytes());
        }
        self.send(MsgType::Data, &p, tx);
    }

    /// The sensor's clock: emit what is due.
    pub fn tick(&mut self, now_ms: u32, tx: &mut Vec<u8>) {
        if !self.streaming || !self.contact {
            return;
        }
        if self
            .last_batch
            .is_none_or(|t| now_ms.wrapping_sub(t) >= BATCH_MS)
        {
            self.last_batch = Some(now_ms);
            let mut batch = [0i16; (PLETH_HZ * BATCH_MS / 1000) as usize];
            for s in &mut batch {
                *s = Emu::pleth_sample(self.sample_no);
                self.sample_no = self.sample_no.wrapping_add(1);
            }
            self.data(CH_PLETH, now_ms, &batch, tx);
        }
        if self
            .last_numeric
            .is_none_or(|t| now_ms.wrapping_sub(t) >= 1000)
        {
            self.last_numeric = Some(now_ms);
            let (spo2, pr) = (self.spo2, self.pr);
            self.data(CH_SPO2, now_ms, &[spo2], tx);
            self.data(CH_PR, now_ms, &[pr], tx);
        }
    }
}
