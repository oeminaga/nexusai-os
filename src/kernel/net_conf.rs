//! Persisted IPv4 interface configuration (`/etc/net.conf`): pure encode /
//! decode and `net config static` argument parsing.  Host-mounted by
//! `tests/kernel_unit_tests.rs` as `net_conf`, next to `net_route`, because it
//! reaches the config model as `super::net_route`.
//!
//! Why a file (gap review 2026-09-29 networking-13): fixed clinical devices
//! often sit on VLANs without DHCP, and the only fallback was QEMU's
//! 10.0.2.15.  The format is line-oriented `key=value`, machine-written by
//! `net config`.  Decode is strict — an unknown key, a duplicate key or an
//! invalid address rejects the WHOLE file — so a corrupted file falls back
//! to DHCP instead of half-configuring the interface.  The file is not
//! signed: see the NET plan's owner decision on C-SIGNEDCONF; every write
//! is audited by netcfg.

use super::net_route::{
    describe_addressing, format_ipv4, mask_from_prefix, validate, ConfigError, Ipv4Config,
};
use core::fmt::Write as _;

pub const NET_CONF_PATH: &str = "/etc/net.conf";
pub const NET_CONF_MAX_BYTES: usize = 512;
const FORMAT_VERSION: &str = "1";

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum NetMode {
    Dhcp,
    Static,
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub struct NetConf {
    pub mode: NetMode,
    /// Meaningful only for `NetMode::Static`; `Ipv4Config::UNSET` otherwise.
    pub static_cfg: Ipv4Config,
}

impl NetConf {
    pub const DEFAULT: NetConf = NetConf {
        mode: NetMode::Dhcp,
        static_cfg: Ipv4Config::UNSET,
    };
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum NetConfError {
    TooLarge,
    NotUtf8,
    BadLine,
    UnknownKey,
    DuplicateKey,
    BadVersion,
    BadValue,
    MissingMode,
    MissingAddress,
    Invalid(ConfigError),
}

/// Strict dotted quad: exactly four 1-3 digit decimal parts ≤ 255.
pub fn parse_ipv4(s: &str) -> Option<[u8; 4]> {
    let mut out = [0u8; 4];
    let mut n = 0usize;
    for part in s.split('.') {
        if n == 4 || part.is_empty() || part.len() > 3 || !part.bytes().all(|b| b.is_ascii_digit())
        {
            return None;
        }
        let v: u16 = part.parse().ok()?;
        if v > 255 {
            return None;
        }
        out[n] = v as u8;
        n += 1;
    }
    if n == 4 {
        Some(out)
    } else {
        None
    }
}

pub fn encode(conf: &NetConf) -> alloc::string::String {
    let mut s = alloc::string::String::from(
        "# NexusAI OS IPv4 configuration - written by `net config`; do not hand-edit\n",
    );
    s.push_str("version=1\n");
    match conf.mode {
        NetMode::Dhcp => s.push_str("mode=dhcp\n"),
        NetMode::Static => {
            let c = &conf.static_cfg;
            s.push_str("mode=static\n");
            let _ = writeln!(s, "addr={}", format_ipv4(c.addr));
            let _ = writeln!(s, "prefix={}", c.prefix_len().unwrap_or(0));
            if let Some(g) = c.gateway {
                let _ = writeln!(s, "gateway={}", format_ipv4(g));
            }
            if let Some(d) = c.dns[0] {
                let _ = writeln!(s, "dns1={}", format_ipv4(d));
            }
            if let Some(d) = c.dns[1] {
                let _ = writeln!(s, "dns2={}", format_ipv4(d));
            }
        }
    }
    s
}

fn put<'a>(slot: &mut Option<&'a str>, v: &'a str) -> Result<(), NetConfError> {
    if slot.is_some() {
        return Err(NetConfError::DuplicateKey);
    }
    *slot = Some(v);
    Ok(())
}

fn opt_ip(v: Option<&str>) -> Result<Option<[u8; 4]>, NetConfError> {
    match v {
        Some(s) => parse_ipv4(s).map(Some).ok_or(NetConfError::BadValue),
        None => Ok(None),
    }
}

pub fn decode(bytes: &[u8]) -> Result<NetConf, NetConfError> {
    if bytes.len() > NET_CONF_MAX_BYTES {
        return Err(NetConfError::TooLarge);
    }
    let text = core::str::from_utf8(bytes).map_err(|_| NetConfError::NotUtf8)?;
    let (mut version, mut mode, mut addr, mut prefix) = (None, None, None, None);
    let (mut gateway, mut dns1, mut dns2) = (None, None, None);
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (key, value) = line.split_once('=').ok_or(NetConfError::BadLine)?;
        let (key, value) = (key.trim(), value.trim());
        match key {
            "version" => put(&mut version, value)?,
            "mode" => put(&mut mode, value)?,
            "addr" => put(&mut addr, value)?,
            "prefix" => put(&mut prefix, value)?,
            "gateway" => put(&mut gateway, value)?,
            "dns1" => put(&mut dns1, value)?,
            "dns2" => put(&mut dns2, value)?,
            _ => return Err(NetConfError::UnknownKey),
        }
    }
    if version != Some(FORMAT_VERSION) {
        return Err(NetConfError::BadVersion);
    }
    match mode {
        Some("dhcp") => {
            if addr.is_some()
                || prefix.is_some()
                || gateway.is_some()
                || dns1.is_some()
                || dns2.is_some()
            {
                return Err(NetConfError::BadValue);
            }
            Ok(NetConf::DEFAULT)
        }
        Some("static") => {
            let addr = parse_ipv4(addr.ok_or(NetConfError::MissingAddress)?)
                .ok_or(NetConfError::BadValue)?;
            let prefix: u8 = prefix
                .ok_or(NetConfError::BadValue)?
                .parse()
                .map_err(|_| NetConfError::BadValue)?;
            let netmask = mask_from_prefix(prefix).ok_or(NetConfError::BadValue)?;
            let cfg = Ipv4Config {
                addr,
                netmask,
                gateway: opt_ip(gateway)?,
                dns: [opt_ip(dns1)?, opt_ip(dns2)?],
            };
            validate(&cfg).map_err(NetConfError::Invalid)?;
            Ok(NetConf {
                mode: NetMode::Static,
                static_cfg: cfg,
            })
        }
        Some(_) => Err(NetConfError::BadValue),
        None => Err(NetConfError::MissingMode),
    }
}

/// `net config static A.B.C.D/P [gw A.B.C.D] [dns A.B.C.D [A.B.C.D]]`.
pub fn parse_static_args(text: &str) -> Result<Ipv4Config, NetConfError> {
    let mut it = text.split_ascii_whitespace();
    let cidr = it.next().ok_or(NetConfError::MissingAddress)?;
    let (a, p) = cidr.split_once('/').ok_or(NetConfError::BadValue)?;
    let addr = parse_ipv4(a).ok_or(NetConfError::BadValue)?;
    let prefix: u8 = p.parse().map_err(|_| NetConfError::BadValue)?;
    let netmask = mask_from_prefix(prefix).ok_or(NetConfError::BadValue)?;
    let mut gateway = None;
    let mut dns = [None, None];
    let mut dns_seen = 0usize;
    let mut in_dns_list = false;
    while let Some(tok) = it.next() {
        match tok {
            "gw" | "gateway" => {
                if gateway.is_some() {
                    return Err(NetConfError::DuplicateKey);
                }
                let v = it.next().ok_or(NetConfError::BadValue)?;
                gateway = Some(parse_ipv4(v).ok_or(NetConfError::BadValue)?);
                in_dns_list = false;
            }
            "dns" => {
                if dns_seen != 0 {
                    return Err(NetConfError::DuplicateKey);
                }
                let v = it.next().ok_or(NetConfError::BadValue)?;
                dns[0] = Some(parse_ipv4(v).ok_or(NetConfError::BadValue)?);
                dns_seen = 1;
                in_dns_list = true;
            }
            other if in_dns_list && dns_seen == 1 => {
                dns[1] = Some(parse_ipv4(other).ok_or(NetConfError::BadValue)?);
                dns_seen = 2;
                in_dns_list = false;
            }
            _ => return Err(NetConfError::UnknownKey),
        }
    }
    let cfg = Ipv4Config {
        addr,
        netmask,
        gateway,
        dns,
    };
    validate(&cfg).map_err(NetConfError::Invalid)?;
    Ok(cfg)
}

/// `net config` line.
pub fn describe(conf: &NetConf) -> alloc::string::String {
    match conf.mode {
        NetMode::Dhcp => alloc::string::String::from("mode=dhcp"),
        NetMode::Static => alloc::format!("mode=static {}", describe_addressing(&conf.static_cfg)),
    }
}
