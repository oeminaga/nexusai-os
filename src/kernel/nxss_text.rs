//! NXSS text lines (2026-11-30, sensor sources): the same sensor stream as
//! `nxss_proto`, written as checksummed ASCII lines in the NMEA 0183 style
//! every embedded developer already knows:
//!
//! ```text
//! $NXI,1,Acme,Ox1,0001*hh        identity: protocol version, vendor, model, serial
//! $NXC,0,spo2,%,0*hh             channel: number, catalog id, unit, scale exponent
//! $NXC,2,pleth,a.u.,-3,100*hh    ... a wave adds its sample rate
//! $NXE*hh                        end of the description
//! $NXD,0,97*hh                   data: channel, value[,value...]
//! $NXS,0,2*hh                    status: channel (255 = device), code
//! host to sensor:  $NXH,1*hh hello   $NXG*hh go   $NXP*hh stop
//! ```
//!
//! `hh` is the XOR of every byte between `$` and `*`, two upper-case hex
//! digits.  A sensor can be brought up with `printf` and a terminal; the
//! host treats the result exactly like the binary form (same catalog check,
//! same scaling, same no-alarm rule).  The 8-bit checksum is weaker than
//! the binary frame's CRC-32C: text is the fast way in, binary is the form
//! for a product.
//!
//! Pure leaf, untrusted input: bounded line, ASCII only, no panics.
#![allow(dead_code)]

use super::nxss_proto::{StatusCode, MAX_STR};
use alloc::string::String;
use alloc::vec::Vec;

/// Longest accepted line, `$` to the checksum.  A 100 ms wave batch of ten
/// 6-character values fits several times over.
pub const MAX_LINE: usize = 512;

/// XOR of `body` (the bytes between `$` and `*`).
pub fn checksum(body: &[u8]) -> u8 {
    body.iter().fold(0, |a, b| a ^ b)
}

/// Append `$<body>*hh\r\n`.
pub fn encode_line(body: &str, out: &mut Vec<u8>) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let c = checksum(body.as_bytes());
    out.push(b'$');
    out.extend_from_slice(body.as_bytes());
    out.push(b'*');
    out.push(HEX[usize::from(c >> 4)]);
    out.push(HEX[usize::from(c & 15)]);
    out.extend_from_slice(b"\r\n");
}

/// Assembles lines from a byte stream and hands out the bodies whose
/// checksum is right.
pub struct LineReader {
    buf: Vec<u8>,
    /// Between a `$` and the end of its line.
    open: bool,
    /// Lines dropped: bad checksum, too long, non-ASCII.
    pub dropped: u32,
}

impl Default for LineReader {
    fn default() -> Self {
        Self::new()
    }
}

fn hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'A'..=b'F' => Some(b - b'A' + 10),
        b'a'..=b'f' => Some(b - b'a' + 10),
        _ => None,
    }
}

impl LineReader {
    pub fn new() -> LineReader {
        LineReader {
            buf: Vec::with_capacity(MAX_LINE),
            open: false,
            dropped: 0,
        }
    }

    /// Consume `bytes`; `sink(body)` for every verified line.
    pub fn feed(&mut self, bytes: &[u8], mut sink: impl FnMut(&str)) {
        for &b in bytes {
            match b {
                b'$' => {
                    // A `$` inside a line: the previous one was cut short.
                    if self.open {
                        self.dropped = self.dropped.saturating_add(1);
                    }
                    self.buf.clear();
                    self.open = true;
                }
                b'\r' | b'\n' => {
                    if self.open {
                        self.open = false;
                        match Self::verify(&self.buf) {
                            Some(body) => sink(body),
                            None => self.dropped = self.dropped.saturating_add(1),
                        }
                    }
                }
                _ if self.open => {
                    if self.buf.len() >= MAX_LINE || !(0x20..0x7F).contains(&b) {
                        self.open = false;
                        self.dropped = self.dropped.saturating_add(1);
                    } else {
                        self.buf.push(b);
                    }
                }
                // Noise between lines.
                _ => {}
            }
        }
    }

    fn verify(line: &[u8]) -> Option<&str> {
        let n = line.len();
        if n < 3 || line[n - 3] != b'*' {
            return None;
        }
        let want = (hex(line[n - 2])? << 4) | hex(line[n - 1])?;
        let body = &line[..n - 3];
        if checksum(body) != want {
            return None;
        }
        core::str::from_utf8(body).ok()
    }
}

/// One channel line.  The kind is not on the wire: the host takes it from
/// the catalog entry of `id`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextChannel {
    pub channel: u8,
    pub id: String,
    pub unit: String,
    pub scale_exp: i8,
    /// 0 unless the line carried a rate (waves).
    pub rate_hz: u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TextMsg<'a> {
    Ident {
        version: u8,
        vendor: String,
        model: String,
        serial: String,
    },
    Channel(TextChannel),
    End,
    /// The values are still text: `values()` parses them.
    Data {
        channel: u8,
        values: &'a str,
    },
    Status {
        channel: u8,
        code: StatusCode,
    },
    Hello {
        version: u8,
    },
    Go,
    Stop,
}

fn field(s: &str) -> Option<String> {
    (!s.is_empty() && s.len() <= MAX_STR).then(|| String::from(s))
}

/// Parse a verified line body.  `None` for an unknown sentence or a
/// malformed field.
pub fn parse(body: &str) -> Option<TextMsg<'_>> {
    let (tag, rest) = body.split_once(',').unwrap_or((body, ""));
    let mut f = rest.split(',');
    match tag {
        "NXI" => {
            let version = f.next()?.parse().ok()?;
            let vendor = field(f.next()?)?;
            let model = field(f.next()?)?;
            let serial = field(f.next()?)?;
            f.next().is_none().then_some(TextMsg::Ident {
                version,
                vendor,
                model,
                serial,
            })
        }
        "NXC" => {
            let channel = f.next()?.parse().ok()?;
            let id = field(f.next()?)?;
            let unit = field(f.next()?)?;
            let scale_exp = f.next()?.parse().ok()?;
            let rate_hz = match f.next() {
                Some(r) => r.parse().ok()?,
                None => 0,
            };
            f.next().is_none().then_some(TextMsg::Channel(TextChannel {
                channel,
                id,
                unit,
                scale_exp,
                rate_hz,
            }))
        }
        "NXE" => rest.is_empty().then_some(TextMsg::End),
        "NXD" => {
            let (ch, values) = rest.split_once(',')?;
            Some(TextMsg::Data {
                channel: ch.parse().ok()?,
                values,
            })
        }
        "NXS" => {
            let channel = f.next()?.parse().ok()?;
            let code = StatusCode::from_u8(f.next()?.parse().ok()?)?;
            f.next()
                .is_none()
                .then_some(TextMsg::Status { channel, code })
        }
        "NXH" => {
            let version = f.next()?.parse().ok()?;
            f.next().is_none().then_some(TextMsg::Hello { version })
        }
        "NXG" => rest.is_empty().then_some(TextMsg::Go),
        "NXP" => rest.is_empty().then_some(TextMsg::Stop),
        _ => None,
    }
}

/// Parse a `Data` value list into `out` (cleared first).  `None` when a
/// value is not an integer or there are more than `max`; nothing partial is
/// ever used.
pub fn values(list: &str, max: usize, out: &mut Vec<i32>) -> Option<()> {
    out.clear();
    for v in list.split(',') {
        if out.len() >= max {
            out.clear();
            return None;
        }
        match v.parse::<i32>() {
            Ok(x) => out.push(x),
            Err(_) => {
                out.clear();
                return None;
            }
        }
    }
    (!out.is_empty()).then_some(())
}
