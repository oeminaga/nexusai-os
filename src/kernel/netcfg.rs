//! IPv4 bring-up and runtime reconfiguration (gap review 2026-09-29 NET).
//!
//! Policy: persisted static config (`/etc/net.conf`) → DHCP → QEMU-only
//! `SLiRP` fallback.  `net` owns the data path, `dhcp` the protocol,
//! `net_conf` the file format.  Operator changes are audited
//! (`AuditAction::ConfigChange`; SOC2 CC8.1, ISO 27001 A.8.9 configuration
//! management).

use crate::kernel::audit::{audit_log, AuditAction, AuditResult};
use crate::kernel::logging::{self, LogOutcome};
use crate::kernel::net_conf::{self, NetConf, NetMode};
use crate::kernel::net_route::{self, ConfigSource, Ipv4Config, LinkEvent};
use crate::kernel::{dhcp, fs, net};

/// Boot DHCP budget (unchanged from the pre-2026-09 main.rs value).
const BOOT_DHCP_TIMEOUT_LOOPS: u32 = 2_000_000;

/// Static addressing baked into the image (`NEXUSAI_NET_STATIC`, same
/// grammar as `net config static`; `make flash NET_STATIC="192.168.50.2/24"`).
/// Board images use a per-boot filesystem key by default, so `/etc/net.conf`
/// is gone after every reboot and a directly cabled board came up with no
/// address until the operator retyped it (board 2026-11-21).
const BUILD_DEFAULT_STATIC: Option<&str> = option_env!("NEXUSAI_NET_STATIC_DEFAULT");

/// A fixed address waits this long at boot for a link, so its conflict
/// probe is heard (autonegotiation takes 2-3 s).  Until 2026-12-27 the
/// RTL8125B probe made every boot wait, cable or not.
const BOOT_STATIC_LINK_WAIT_MS: u64 = 3_000;

/// Link-local candidates tried before giving up (RFC 3927 §2.2.1 allows
/// ten; each costs one ~1 s ARP probe at boot).
#[cfg(feature = "soc-rk3588")]
const LINK_LOCAL_ATTEMPTS: u32 = 4;

fn tick() -> u64 {
    crate::arch::aarch64::counter_value()
}

/// The baked default, or `None` when unset or unparsable (reported once).
fn build_default_static() -> Option<Ipv4Config> {
    let text = BUILD_DEFAULT_STATIC?.trim();
    if text.is_empty() {
        return None;
    }
    match net_conf::parse_static_args(text) {
        Ok(cfg) => Some(cfg),
        Err(e) => {
            let line = alloc::format!("nexusai: build default NEXUSAI_NET_STATIC rejected ({e:?})");
            crate::kernel::cli::emit_background_line(&line);
            None
        }
    }
}

/// Persisted configuration; DHCP when the file is absent or rejected.
pub fn load_conf() -> NetConf {
    load_saved().unwrap_or(NetConf::DEFAULT)
}

/// `None` when `/etc/net.conf` does not exist (the operator has not chosen
/// a mode on this filesystem), so boot may use the baked default.
fn load_saved() -> Option<NetConf> {
    let mut buf = [0u8; net_conf::NET_CONF_MAX_BYTES + 1];
    let Ok(n) = fs::read_file_path(net_conf::NET_CONF_PATH, &mut buf) else {
        return None;
    };
    Some(match net_conf::decode(&buf[..n]) {
        Ok(c) => c,
        Err(e) => {
            let line = alloc::format!(
                "nexusai: {} rejected ({:?}); using DHCP",
                net_conf::NET_CONF_PATH,
                e
            );
            crate::kernel::cli::emit_background_line(&line);
            logging::log_security(
                tick(),
                "net",
                "config-load",
                net_conf::NET_CONF_PATH,
                LogOutcome::Failure,
                "decode-rejected",
            );
            NetConf::DEFAULT
        }
    })
}

fn save_conf(conf: &NetConf) -> Result<(), &'static str> {
    let _ = fs::create_dir_path("/etc");
    let text = net_conf::encode(conf);
    let hash = crate::kernel::crypto::crc32(text.as_bytes());
    if fs::upsert_file_path(net_conf::NET_CONF_PATH, text.as_bytes()).is_err() {
        // The live configuration may already have changed (configure_static
        // applies before it persists), so a failed write is audited too —
        // review 2026-09-29 found this path left no audit or security-log
        // entry at all (SOC2 CC8.1, ISO 27001 A.8.9).
        audit_log(
            0,
            AuditAction::ConfigChange,
            "net_ipv4_config_unsaved",
            AuditResult::Failure,
            hash,
        );
        logging::log_security(
            tick(),
            "net",
            "ipv4-config",
            "persist-failed",
            LogOutcome::Failure,
            "operator",
        );
        return Err("applied but not saved: cannot write /etc/net.conf");
    }
    audit_log(
        0,
        AuditAction::ConfigChange,
        "net_ipv4_config",
        AuditResult::Success,
        hash,
    );
    Ok(())
}

/// Configure IPv4 at boot.  Returns the address in use (0.0.0.0 = none).
///
/// Order (2026-11-21): the operator's saved `/etc/net.conf` (static, or an
/// explicit DHCP choice) → the image's baked static default when no file
/// exists → DHCP → on boards a self-assigned link-local address, on QEMU
/// the `SLiRP` plan.  `net config dhcp|static` overrides any of it at
/// runtime.
pub fn boot_bring_up() -> [u8; 4] {
    let saved = load_saved();
    let (cfg, src) = match saved {
        Some(conf) if conf.mode == NetMode::Static => (Some(conf.static_cfg), ConfigSource::Static),
        Some(_) => (None, ConfigSource::None), // operator chose DHCP
        None => (build_default_static(), ConfigSource::BuildDefault),
    };
    if let Some(cfg) = cfg {
        let _ = net::boot_wait_link(BOOT_STATIC_LINK_WAIT_MS);
        match apply_static(&cfg, src) {
            Ok(()) => return cfg.addr,
            Err(why) => {
                let line = alloc::format!(
                    "nexusai: {} IPv4 config not applied ({why}); falling back to DHCP",
                    src.as_str()
                );
                crate::kernel::cli::emit_background_line(&line);
            }
        }
    }
    // No link (yet): three DISCOVER rounds into a dead wire only hold the
    // boot up (2026-12-27).  `poll` starts DHCP as soon as the link is up.
    if !net::link_is_up() {
        crate::kernel::console_log::status_note(
            "nexusai: no network link yet - DHCP starts when it comes up",
        );
        return no_lease_fallback();
    }
    if let Some(lease) = dhcp::acquire_and_bind(BOOT_DHCP_TIMEOUT_LOOPS) {
        return lease.ip;
    }
    no_lease_fallback()
}

fn apply_static(cfg: &Ipv4Config, src: ConfigSource) -> Result<(), &'static str> {
    net_route::validate(cfg).map_err(|_| "invalid addressing")?;
    if net::probe_address_conflict(cfg.addr) {
        return Err("address in use on the LAN");
    }
    if !net::set_ipv4_config(*cfg, src) {
        return Err("stack refused the configuration");
    }
    dhcp::stop();
    net::send_arp_announcement();
    net::send_gratuitous_arp();
    let line = alloc::format!(
        "nexusai: {} ipv4 {}",
        src.as_str(),
        net_route::describe_addressing(cfg)
    );
    crate::kernel::cli::emit_background_line(&line);
    Ok(())
}

/// `net config static …`: probe, release any DHCP lease, apply, persist, audit.
pub fn configure_static(cfg: Ipv4Config) -> Result<(), &'static str> {
    if dhcp::exchange_in_progress() {
        return Err("a DHCP exchange is in progress; retry in a few seconds");
    }
    net_route::validate(&cfg).map_err(|_| "invalid addressing")?;
    if !net::is_up() {
        return Err("network interface is down");
    }
    if cfg.addr != net::ipv4_config().addr && net::probe_address_conflict(cfg.addr) {
        return Err("address in use on the LAN");
    }
    dhcp::release();
    if !net::set_ipv4_config(cfg, ConfigSource::Static) {
        dhcp::start_selecting_now();
        return Err("stack refused the configuration");
    }
    net::send_arp_announcement();
    net::send_gratuitous_arp();
    save_conf(&NetConf {
        mode: NetMode::Static,
        static_cfg: cfg,
    })?;
    logging::log_security(
        tick(),
        "net",
        "ipv4-config",
        "static",
        LogOutcome::Success,
        "operator",
    );
    Ok(())
}

/// `net config dhcp`: persist DHCP mode and start discovery now.
pub fn configure_dhcp() -> Result<(), &'static str> {
    if dhcp::exchange_in_progress() {
        return Err("a DHCP exchange is in progress; retry in a few seconds");
    }
    save_conf(&NetConf::DEFAULT)?;
    if net::ipv4_config_source() != ConfigSource::Dhcp {
        let _ = net::set_ipv4_config(Ipv4Config::UNSET, ConfigSource::None);
        dhcp::start_selecting_now();
    }
    logging::log_security(
        tick(),
        "net",
        "ipv4-config",
        "dhcp",
        LogOutcome::Success,
        "operator",
    );
    Ok(())
}

fn no_lease_fallback() -> [u8; 4] {
    dhcp::start_selecting();
    // QEMU virt only: SLiRP's fixed plan
    // (https://wiki.qemu.org/Documentation/Networking#User_Networking_(SLIRP)).
    // Pre-2026-09 every build — including the Orange Pi 5B — silently
    // adopted 10.0.2.15 here (gap review networking-13).
    #[cfg(not(feature = "soc-rk3588"))]
    {
        let slirp = Ipv4Config {
            addr: [10, 0, 2, 15],
            netmask: [255, 255, 255, 0],
            gateway: Some([10, 0, 2, 2]),
            dns: [Some([10, 0, 2, 3]), None],
        };
        if net::set_ipv4_config(slirp, ConfigSource::QemuFallback) {
            crate::kernel::cli::emit_background_line(
                "nexusai: dhcp unavailable, using QEMU SLiRP fallback 10.0.2.15/24 gw 10.0.2.2 (DHCP retries in background)",
            );
            return slirp.addr;
        }
    }
    // Boards: self-assign a link-local address (RFC 3927) so a cable with
    // no DHCP server — a laptop plugged straight in — still gets the device
    // on the wire with no typing.  DHCP stays in Selecting and replaces it
    // on the first lease (2026-11-21).
    #[cfg(feature = "soc-rk3588")]
    {
        let mac = net::our_mac();
        for attempt in 0..LINK_LOCAL_ATTEMPTS {
            let cfg = net_route::link_local_candidate(mac, attempt);
            if net::probe_address_conflict(cfg.addr) {
                continue;
            }
            if net::set_ipv4_config(cfg, ConfigSource::LinkLocal) {
                net::send_arp_announcement();
                net::send_gratuitous_arp();
                let line = alloc::format!(
                    "nexusai: dhcp unavailable, self-assigned link-local {} (DHCP retries in background; or: net config static <a.b.c.d>/<prefix>)",
                    net_route::describe_addressing(&cfg)
                );
                crate::kernel::cli::emit_background_line(&line);
                return cfg.addr;
            }
        }
    }
    crate::kernel::cli::emit_background_line(
        "nexusai: dhcp unavailable - no IPv4 address; DHCP retries in background (or: net config static <a.b.c.d>/<prefix> gw <a.b.c.d> dns <a.b.c.d>)",
    );
    [0, 0, 0, 0]
}

/// Periodic upkeep from the 100 Hz service task: link monitor, then DHCP.
pub fn poll() {
    if let Some(ev) = net::link_poll() {
        match ev {
            LinkEvent::WentDown => {
                crate::kernel::cli::emit_background_line("nexusai: eth link down");
            }
            LinkEvent::CameUp => {
                crate::kernel::cli::emit_background_line("nexusai: eth link up");
                match net::ipv4_config_source() {
                    ConfigSource::Static | ConfigSource::BuildDefault => {
                        net::send_arp_announcement();
                        net::send_gratuitous_arp();
                    }
                    ConfigSource::LinkLocal => {
                        // Re-claim the address, and look for a DHCP server
                        // on what may be a different network now.
                        net::send_arp_announcement();
                        net::send_gratuitous_arp();
                        dhcp::on_link_up();
                    }
                    _ => dhcp::on_link_up(),
                }
            }
        }
    }
    // No DHCP traffic into a dead link.  Lease timers keep running (elapsed
    // time is measured from bind), so an expiry during a long unplug is
    // handled at the next link-up.
    if net::link_is_up() {
        dhcp::poll();
    }
}
