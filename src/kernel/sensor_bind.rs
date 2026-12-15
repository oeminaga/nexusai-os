//! Saved sensor binding (2026-11-30, sensor sources): the text format of
//! `/etc/agentic/medical/sources.conf` and the rule for reconnecting after
//! a reboot.
//!
//! Pure leaf (`alloc` only), host-tested.  The file is kernel-written only;
//! a hand-edited or damaged file is rejected whole, never half-applied.
//!
//! Reconnect rule (ISO 14971 - a different device silently taking a bed's
//! place): the operator confirmed ONE physical sensor.  After a reboot the
//! host reconnects on its own only when the sensor that answers reports the
//! same vendor, model and serial AND the same inputs.  Anything else waits
//! for a new confirmation.
#![allow(dead_code)]

use alloc::string::String;
use alloc::vec::Vec;

pub const CONF_PATH: &str = "/etc/agentic/medical/sources.conf";
pub const CONF_MAX_BYTES: usize = 2048;
const MAGIC: &str = "nxsources 1";
const MAX_FIELD: usize = 32;
const MAX_FEEDS: usize = 32;
/// `vitals::MAX_BEDS`, restated: this leaf imports nothing.
const MAX_BEDS: usize = 9;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Binding {
    /// How the sensor is reached (`emulator` today; `uart`, `usb` later).
    pub transport: String,
    pub bed: usize,
    pub vendor: String,
    pub model: String,
    pub serial: String,
    /// Catalog ids, in the sensor's channel order.
    pub feeds: Vec<String>,
}

fn clean(s: &str) -> bool {
    !s.is_empty() && s.len() <= MAX_FIELD && s.bytes().all(|b| (0x20..0x7F).contains(&b))
}

impl Binding {
    fn valid(&self) -> bool {
        clean(&self.transport)
            && !self.transport.contains(' ')
            && self.bed < MAX_BEDS
            && clean(&self.vendor)
            && clean(&self.model)
            && clean(&self.serial)
            && !self.feeds.is_empty()
            && self.feeds.len() <= MAX_FEEDS
            && self.feeds.iter().all(|f| clean(f) && !f.contains(' '))
    }

    /// One `key value` per line; values may contain spaces.  `None` when a
    /// field cannot be stored faithfully.
    pub fn serialize(&self) -> Option<String> {
        if !self.valid() {
            return None;
        }
        Some(alloc::format!(
            "{MAGIC}\ntransport {}\nbed {}\nvendor {}\nmodel {}\nserial {}\nfeeds {}\nend\n",
            self.transport,
            self.bed,
            self.vendor,
            self.model,
            self.serial,
            self.feeds.join(" ")
        ))
    }

    /// Strict: the magic line, exactly the six keys, once each, in order,
    /// then `end`.  Anything else is an error code.
    pub fn parse(text: &str) -> Result<Binding, &'static str> {
        if text.len() > CONF_MAX_BYTES {
            return Err("too-large");
        }
        let mut lines = text.lines();
        if lines.next() != Some(MAGIC) {
            return Err("bad-magic");
        }
        let mut take = |key: &'static str| -> Result<&str, &'static str> {
            let line = lines.next().ok_or("truncated")?;
            let (k, v) = line.split_once(' ').ok_or("bad-line")?;
            if k == key {
                Ok(v)
            } else {
                Err("bad-key")
            }
        };
        let transport = String::from(take("transport")?);
        let bed = take("bed")?.parse::<usize>().map_err(|_| "bad-bed")?;
        let vendor = String::from(take("vendor")?);
        let model = String::from(take("model")?);
        let serial = String::from(take("serial")?);
        let feeds = take("feeds")?.split(' ').map(String::from).collect();
        // The terminator: a file cut short by a power loss must not parse
        // as a shorter, different binding (host test: every prefix).
        if lines.next() != Some("end") || !text.ends_with("end\n") {
            return Err("truncated");
        }
        if lines.next().is_some() {
            return Err("trailing");
        }
        let b = Binding {
            transport,
            bed,
            vendor,
            model,
            serial,
            feeds,
        };
        if b.valid() {
            Ok(b)
        } else {
            Err("bad-value")
        }
    }

    /// Is the sensor that answered the one the operator confirmed?
    pub fn same_sensor(&self, vendor: &str, model: &str, serial: &str, feeds: &[String]) -> bool {
        self.vendor == vendor && self.model == model && self.serial == serial && self.feeds == feeds
    }
}
