//! `bt` console verb (2026-12-19): Bluetooth Low Energy from the console.
//!
//! `bt status | on | off | scan [secs] | devices | connect <addr|#n> |
//!  disconnect <c> | pair <c> | confirm <c> yes|no | passkey <c> <digits> |
//!  bonds | forget <addr> | services <c> | chars <c> [start end] |
//!  descs <c> <start> <end> | read <c> <handle> | write <c> <handle> <hex> |
//!  subscribe <c> <handle> [off] | notes [c]`
//!
//! Who may do what (the service, `bt_svc.rs`, holds the rest):
//!  * `on`, `off`, `pair`, `forget` change what the device trusts or
//!    radiates: the LOCAL console, never agent origin, and an Admin sign-in
//!    `--by <user> <password> <code>`; audited `bluetooth/switch` and
//!    `bluetooth/bond`.  `confirm` and `passkey` answer that pairing: only a
//!    line a person typed there.
//!  * A signed policy (`bt_policy`, 2026-12-29) can let anybody at the local
//!    console `pair` a sensor it lists, in a line they type themselves, and
//!    can refuse an Admin.
//!  * Everything else that uses the radio is refused for agent origin.
//!    An agent may read `status`, `devices` and `bonds`.
//!  * Values read from a device and notifications are printed with
//!    `write_echo`, so they never reach the persisted console log (a sensor
//!    value may be patient data); nothing about them is audited.
//!  * Names from the air are sanitised by the service before they are
//!    printed.
//!
//! BOARD-UNVERIFIED.  `make test-bt` runs it against the simulated
//! controller.

use alloc::string::String;
use alloc::vec::Vec;

use nxbt::{Addr, Uuid};
use nxmdm::bluetooth::{Level, No};

use crate::drivers::uart::Uart;
use crate::kernel::bt_policy::{self, InForce};
use crate::kernel::bt_svc::{self as svc, addr_text, BtError, Pairing, Phase};

const USAGE: &[&str] = &[
    "bt: usage",
    "  bt status | devices | bonds",
    "  bt on|off --by <admin> <password> <code>",
    "  bt scan [seconds] | connect <address|#n> | disconnect <c>",
    "  bt pair <c> [--by <admin> <password> <code>] | confirm <c> yes|no | passkey <c> <digits>",
    "  bt forget <address> --by <admin> <password> <code>",
    "  bt services <c> | chars <c> [start end] | descs <c> <start> <end>",
    "  bt read <c> <handle> | write <c> <handle> <hex> | subscribe <c> <handle> [off] | notes [c]",
];

pub(crate) fn uuid_text(u: &Uuid) -> String {
    match u {
        Uuid::U16(v) => alloc::format!("{v:04x}"),
        Uuid::U128(b) => {
            let mut s = String::new();
            for (i, v) in b.iter().rev().enumerate() {
                if matches!(i, 4 | 6 | 8 | 10) {
                    s.push('-');
                }
                s.push_str(&alloc::format!("{v:02x}"));
            }
            s
        }
    }
}

/// A few well-known names, so a listing reads without a table at hand.
fn uuid_name(u: &Uuid) -> &'static str {
    match u {
        Uuid::U16(0x1800) => " generic access",
        Uuid::U16(0x1801) => " generic attribute",
        Uuid::U16(0x180A) => " device information",
        Uuid::U16(0x180D) => " heart rate",
        Uuid::U16(0x180F) => " battery",
        Uuid::U16(0x1809) => " health thermometer",
        Uuid::U16(0x1810) => " blood pressure",
        Uuid::U16(0x1822) => " pulse oximeter",
        Uuid::U16(0x1808) => " glucose",
        Uuid::U16(0x2A00) => " device name",
        Uuid::U16(0x2A19) => " battery level",
        Uuid::U16(0x2A37) => " heart rate measurement",
        Uuid::U16(0x2A38) => " body sensor location",
        Uuid::U16(0x2902) => " notification switch",
        _ => "",
    }
}

fn props_text(p: u8) -> String {
    use nxbt::att::prop;
    let mut s = String::new();
    for (bit, name) in [
        (prop::READ, "read"),
        (prop::WRITE, "write"),
        (prop::WRITE_NO_RSP, "write-no-answer"),
        (prop::NOTIFY, "notify"),
        (prop::INDICATE, "indicate"),
    ] {
        if p & bit != 0 {
            if !s.is_empty() {
                s.push(',');
            }
            s.push_str(name);
        }
    }
    s
}

pub(crate) fn parse_addr(s: &str) -> Option<Addr> {
    if let Some(n) = s.strip_prefix('#') {
        let i: usize = n.parse().ok()?;
        return svc::seen().get(i.checked_sub(1)?).map(|d| d.addr);
    }
    let mut b = [0u8; 6];
    let mut parts = s.split(':');
    for v in b.iter_mut() {
        let p = parts.next()?;
        if p.len() != 2 {
            return None;
        }
        *v = u8::from_str_radix(p, 16).ok()?;
    }
    if parts.next().is_some() {
        return None;
    }
    // A device heard in the last scan keeps the address type it used; one
    // nobody heard has the type the signed policy lists it with.
    let listed = bt_policy::policy().and_then(|p| p.sensors.into_iter().find(|s| s.address == b));
    let d = Addr::from_display(listed.is_some_and(|s| s.random).into(), b);
    Some(
        svc::seen()
            .iter()
            .map(|s| s.addr)
            .find(|a| a.bytes == d.bytes)
            .unwrap_or(d),
    )
}

fn parse_hex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 || s.len() > 2 * nxbt::ATT_VALUE_MAX {
        return None;
    }
    (0..s.len() / 2)
        .map(|i| u8::from_str_radix(s.get(2 * i..2 * i + 2)?, 16).ok())
        .collect()
}

/// A number, decimal or `0x` hex.
fn num<T: TryFrom<u64>>(s: Option<&&str>) -> Option<T> {
    let s = s?;
    let v = match s.strip_prefix("0x") {
        Some(h) => u64::from_str_radix(h, 16).ok()?,
        None => s.parse::<u64>().ok()?,
    };
    T::try_from(v).ok()
}

fn fail(uart: &mut Uart, e: BtError) {
    if let Some(word) = e.policy_word() {
        svc::audit_denied("bluetooth/policy", word);
    }
    uart.write_line(&alloc::format!("bt: {}", e.text()));
}

/// A value from a device: hex and its printable form, never tee'd.
/// A value the agent reads is output of its step, and that goes to the model
/// that plans.  A model on this device may have it; a remote one never
/// (security review 2026-12-30): then only the count is said.
fn agent_value_withheld(uart: &mut Uart, agent: bool) -> bool {
    let remote = crate::kernel::llm_remote::is_configured()
        && crate::kernel::llm_runtime::priority().allows_remote();
    if agent && remote {
        uart.write_line(
            "bt: value withheld: a remote model is in use (a person reads it with `bt read`)",
        );
    }
    agent && remote
}

fn show_value(uart: &mut Uart, head: &str, data: &[u8]) {
    let mut line = String::from(head);
    for b in data.iter().take(64) {
        line.push_str(&alloc::format!("{b:02x}"));
    }
    if data.len() > 64 {
        line.push_str(&alloc::format!(".. ({} bytes)", data.len()));
    }
    line.push_str("  \"");
    line.extend(data.iter().take(64).map(|&c| {
        if (0x20..0x7F).contains(&c) {
            c as char
        } else {
            '.'
        }
    }));
    line.push_str("\"\r\n");
    uart.write_echo(line.as_bytes());
}

/// The policy in force, also while the radio is off.  No address.
fn policy_line(uart: &mut Uart) {
    let text = bt_policy::ask(|p| {
        match p {
        InForce::None => None,
        InForce::Damaged => Some(String::from(
            "bt: the signed policy cannot be read, nothing uses the radio (`mdm apply`, or a new profile with bluetooth lines)",
        )),
        InForce::Policy(s) => Some(alloc::format!(
            "bt: policy {} (profile {}), {} sensors listed",
            s.policy.level.word(),
            s.seq,
            s.policy.sensors.len()
        )),
    }
    });
    if let Some(text) = text {
        uart.write_line(&text);
    }
}

fn status(uart: &mut Uart) {
    policy_line(uart);
    let Some(st) = svc::status() else {
        uart.write_line(if svc::enabled() {
            "bt: busy, try again"
        } else if svc::may_switch_on().is_err() {
            "bt: off (only a signed profile switches it on)"
        } else {
            "bt: off (a signed profile switches it on, or an Admin with `bt on --by ...`)"
        });
        return;
    };
    let phase = match st.phase {
        Phase::Off => "off",
        Phase::NoController => "no controller found",
        Phase::NoPatch => "controller found, but this image carries no patch for it",
        Phase::Patching => "loading the controller patch",
        Phase::PatchFailed => "the controller patch failed",
        Phase::Starting => "starting",
        Phase::Up => "up",
        Phase::Failed => "the controller stopped answering",
    };
    uart.write_line(&alloc::format!(
        "bt: {phase} (controller: {})",
        st.transport
    ));
    // USB path (2026-12-19): what the board bring-up needs to tell "no hub",
    // "hub but nothing on its ports" and "controller there, link silent"
    // apart.  Counts and ids only, never a packet.
    #[cfg(feature = "bt-usb")]
    {
        let u = crate::drivers::usb_xhci::tree_status();
        let (evt_resets, data_resets, overruns) = crate::drivers::bt_usb::rx_trouble();
        if !u.hub {
            uart.write_line("bt: usb: no hub found on an xHCI root port");
            #[cfg(feature = "soc-rk3588")]
            {
                let (down, line, supply) = crate::drivers::usb2phy_rk3588::hub_path_state();
                uart.write_line(&alloc::format!(
                    "bt: usb: hub supply {}, usb phy {}, line state {line} (0 = nothing attached)",
                    match supply {
                        Some(true) => "on",
                        Some(false) => "OFF",
                        None => "not in the board table",
                    },
                    if down { "POWERED DOWN" } else { "on" },
                ));
            }
        } else {
            let dev = match u.bt {
                Some((vid, pid, port)) => {
                    alloc::format!("controller {vid:04x}:{pid:04x} on hub port {port}")
                }
                None => alloc::string::String::from("no controller on its ports"),
            };
            uart.write_line(&alloc::format!(
                "bt: usb: hub with {} ports{}, {dev}, other-device ports mask 0x{:x}",
                u.hub_ports,
                if u.hub_dead {
                    " (stopped answering)"
                } else {
                    ""
                },
                u.ignored_ports
            ));
            uart.write_line(&alloc::format!(
                "bt: usb: sent commands={} data={} failed={}  received event bytes={} data bytes={} errors={} (last code {})  kept-late lost={} stream resets={}/{} queue full={}",
                u.tx_cmds,
                u.tx_acl,
                u.tx_fails,
                u.rx_evt_bytes,
                u.rx_acl_bytes,
                u.rx_errors,
                u.last_rx_cc,
                u.defer_lost,
                evt_resets,
                data_resets,
                overruns
            ));
        }
    }
    if let Some((i, n)) = st.patch {
        uart.write_line(&alloc::format!("bt: patch part {i} of {n}"));
    }
    if let Some(e) = st.patch_error {
        uart.write_line(&alloc::format!("bt: patch error: {e:?}"));
    }
    if let Some((op, s)) = st.failed {
        uart.write_line(&alloc::format!(
            "bt: last failure: command 0x{op:04x} status 0x{s:02x}"
        ));
    }
    if st.phase == Phase::Up {
        uart.write_line(&alloc::format!(
            "bt: address {}  role central  pairing: LE Secure Connections only{}",
            addr_text(&st.addr),
            if st.scanning { "  scanning" } else { "" }
        ));
    }
    for (i, c, p) in &st.conns {
        let sec = match (c.encrypted, c.authenticated) {
            (true, true) => "encrypted, identity proven",
            (true, false) => "encrypted, identity NOT proven (paired without a code)",
            _ => "not encrypted",
        };
        let pairing = match p {
            Pairing::Confirm(_) | Pairing::Show(_) | Pairing::Ask => "  pairing waits for you",
            Pairing::Running => "  pairing",
            _ => "",
        };
        uart.write_line(&alloc::format!(
            "bt: connection {i}: {}  {sec}  mtu {}{pairing}",
            addr_text(&c.addr),
            c.mtu
        ));
    }
    uart.write_line(&alloc::format!(
        "bt: pairings saved: {}{}  notifications waiting: {}{}",
        st.bonds,
        if st.bonds_saved {
            ""
        } else {
            " (not yet written)"
        },
        st.notes_waiting,
        if st.notes_dropped > 0 {
            alloc::format!(" ({} older ones dropped)", st.notes_dropped)
        } else {
            String::new()
        }
    ));
}

fn devices(uart: &mut Uart, list: &[svc::Seen]) {
    if list.is_empty() {
        uart.write_line("bt: nothing heard (`bt scan`)");
    }
    for (i, d) in list.iter().enumerate() {
        uart.write_line(&alloc::format!(
            "bt: #{} {}  {} dBm  {}{}",
            i + 1,
            addr_text(&d.addr),
            d.rssi,
            if d.name.is_empty() {
                "(no name)"
            } else {
                &d.name
            },
            if d.connectable {
                ""
            } else {
                "  (not connectable)"
            }
        ));
    }
}

fn pairing_result(uart: &mut Uart, conn: u8, r: Result<Pairing, BtError>) {
    match r {
        Ok(Pairing::Done { authenticated: true }) => {
            uart.write_line("bt: paired; the link is encrypted and the device's identity is proven")
        }
        Ok(Pairing::Done { authenticated: false }) => uart.write_line(
            "bt: paired WITHOUT a code (the device has no display or keys): the link is encrypted, but nothing proved it is the device you meant",
        ),
        Ok(Pairing::Confirm(d)) => uart.write_line(&alloc::format!(
            "bt: both devices must show {d:06}.  Same number? `bt confirm {conn} yes` - otherwise `bt confirm {conn} no`"
        )),
        Ok(Pairing::Show(d)) => {
            uart.write_line(&alloc::format!("bt: type {d:06} on the other device"));
            let r = svc::pair_continue(conn);
            pairing_result(uart, conn, r);
        }
        Ok(Pairing::Ask) => uart.write_line(&alloc::format!(
            "bt: the other device shows six digits: `bt passkey {conn} <digits>`"
        )),
        Ok(Pairing::Failed(reason)) => {
            use nxbt::smp_reason as r;
            if reason == r::CODE_REQUIRED {
                let high = bt_policy::policy().is_some_and(|p| p.level == Level::High);
                let no = if high { No::NeedsCode } else { No::NeedsAdmin };
                return fail(uart, BtError::Policy(no));
            }
            let why = match reason {
                r::AUTH_REQUIREMENTS => "the device only offers legacy pairing, which this system refuses",
                r::ENCRYPTION_KEY_SIZE => "the device offers a short key, which this system refuses",
                r::CONFIRM_VALUE_FAILED | r::PASSKEY_ENTRY_FAILED => "the digits did not match",
                r::NUMERIC_COMPARISON_FAILED => "the numbers were not confirmed",
                r::DHKEY_CHECK_FAILED => "the key check failed (possibly someone in between)",
                r::TIMEOUT => "no answer in 30 seconds",
                r::NO_ENTROPY => "the random number generator is not ready",
                r::IDENTITY_NOT_PROVEN => "the device named an identity its address does not prove",
                r::ALREADY_BONDED => "a pairing is already saved for this device; the link was closed. If the device was reset, `bt forget` it first",
                r::NOT_ALLOWED => "the signed policy does not allow this pairing",
                r::NO_ROOM => "no room for another pairing; an Admin has to `bt forget` one",
                _ => "refused",
            };
            uart.write_line(&alloc::format!("bt: pairing failed: {why} (0x{reason:02x})"));
        }
        Ok(Pairing::Idle | Pairing::Running) => uart.write_line("bt: pairing did not finish"),
        Err(e) => fail(uart, e),
    }
}

/// Local console, not an agent, and an Admin.  The Admin's id, or `None`
/// after the refusal was printed and audited.
fn admin(
    uart: &mut Uart,
    local_console: bool,
    by: Option<(&str, &str, &str)>,
    resource: &'static str,
) -> Option<u32> {
    if !local_console {
        uart.write_line("bt: denied: do this on the device's own console");
        svc::audit_denied(resource, "remote");
        return None;
    }
    match crate::kernel::user_cli::sign_in(by) {
        Ok(u) if u.role == crate::kernel::rbac::Role::Admin => Some(u.id),
        Ok(_) => {
            uart.write_line("bt: denied: an Admin sign-in is needed");
            svc::audit_denied(resource, "not-admin");
            None
        }
        Err(_) => {
            uart.write_line(
                "bt: denied: sign in with --by <admin> <password> <code> (see `user list`)",
            );
            svc::audit_denied(resource, "sign-in");
            None
        }
    }
}

/// `typed` = a person typed this very line: not a line of a command file or of
/// `watch`.  A pairing without a sign-in rests on somebody comparing the
/// digits, so nothing else may start or answer one (2026-12-29, review).
pub fn handle(args: &[u8], uart: &mut Uart, local_console: bool, typed: bool) {
    let typed = typed && !crate::drivers::uart::is_intercept_active();
    let text = core::str::from_utf8(args).unwrap_or("");
    let toks: Vec<&str> = text.split_ascii_whitespace().collect();
    let (toks, by) = crate::kernel::user_cli::split_by(&toks);
    let verb = toks.first().copied().unwrap_or("status");
    let agent = crate::kernel::python::script_origin_is_agent();
    let conn = || num::<u8>(toks.get(1));

    match verb {
        "status" => return status(uart),
        "devices" => return devices(uart, &svc::seen()),
        "bonds" => {
            let b = svc::bonds();
            if b.is_empty() {
                uart.write_line("bt: no saved pairings");
            }
            for (a, auth) in b {
                uart.write_line(&alloc::format!(
                    "bt: {}  {}",
                    addr_text(&a),
                    if auth {
                        "identity proven"
                    } else {
                        "paired without a code"
                    }
                ));
            }
            return;
        }
        _ => {}
    }
    // The agent finds devices, connects and talks to them (owner decision
    // 2026-12-30; before it only read status / devices / bonds).  Since the
    // same day (owner: "agent will have access to password for wifi and
    // bluetooth") it also pairs a device IT connected and answers that
    // pairing's digits, at the level of an app (`pair_by_app`: staff under a
    // signed policy, never the Admin, never with a sign-in).  Nobody
    // compares the digits when the agent says yes.  The switch and
    // forgetting stay with a person.  Allowlist: a verb added later is
    // refused.  A signed policy binds these lines like any other (`bt_svc`).
    let agent_may = matches!(
        verb,
        "scan"
            | "connect"
            | "disconnect"
            | "services"
            | "chars"
            | "descs"
            | "read"
            | "write"
            | "subscribe"
            | "notes"
            | "pair"
            | "confirm"
            | "passkey"
    );
    if agent && !agent_may {
        uart.write_line(
            "bt: denied: the switch and forgetting a pairing are the operator's, never by an agent",
        );
        svc::audit_denied("bluetooth", "agent");
        return;
    }
    // Pairing digits are a password: with the local model only (owner,
    // 2026-12-30: "remote should not be allowed to access to password").
    if agent
        && matches!(verb, "pair" | "confirm" | "passkey")
        && crate::kernel::llm_remote::is_configured()
        && crate::kernel::llm_runtime::priority().allows_remote()
    {
        uart.write_line(
            "bt: denied: a remote model is in use; the agent pairs with the local model only",
        );
        svc::audit_denied("bluetooth/bond", "agent-remote-model");
        return;
    }
    // The agent never carries a sign-in.
    if agent && by.is_some() {
        uart.write_line("bt: denied: an agent's line never carries a sign-in");
        svc::audit_denied("bluetooth", "agent-sign-in");
        return;
    }
    // Every verb below uses the radio or shows what a device sent: the
    // device's own console only, like the trust-changing verbs (2026-12-19,
    // security review).  A remote session reads status / devices / bonds.
    if !local_console {
        uart.write_line("bt: denied: do this on the device's own console");
        svc::audit_denied("bluetooth", "remote");
        return;
    }
    let answers = matches!(verb, "confirm" | "passkey");
    if !typed && !agent && (answers || (verb == "pair" && by.is_none())) {
        uart.write_line("bt: denied: a person types this at the device's own console");
        svc::audit_denied("bluetooth/bond", "not-typed");
        return;
    }
    match verb {
        "on" | "off" => {
            if verb == "on" {
                if let Err(e) = svc::may_switch_on() {
                    return fail(uart, e);
                }
            }
            let Some(id) = admin(uart, local_console, by, "bluetooth/switch") else {
                return;
            };
            let on = verb == "on";
            let saved = svc::set_enabled(on, id);
            uart.write_line(match (on, saved) {
                (true, true) => "bt: on (saved); `bt status` shows the controller",
                (true, false) => "bt: on for this boot (the choice could not be saved)",
                (false, true) => "bt: off (saved); every connection is closed",
                (false, false) => "bt: off for this boot (the choice could not be saved)",
            });
        }
        "scan" => {
            let secs = num::<u64>(toks.get(1)).unwrap_or(5);
            if let Err(e) = svc::ready() {
                return fail(uart, e);
            }
            uart.write_line(&alloc::format!(
                "bt: scanning for {} s ...",
                secs.clamp(1, 30)
            ));
            match svc::scan(secs) {
                Ok(list) => devices(uart, &list),
                Err(e) => fail(uart, e),
            }
        }
        "connect" => {
            // A number names a line of the last scan: say why there is none.
            if let Some(n) = toks.get(1).and_then(|s| s.strip_prefix('#')) {
                if let Err(e) = svc::ready() {
                    return fail(uart, e);
                }
                if let Ok(i) = n.parse::<usize>() {
                    let heard = svc::seen().len();
                    if heard == 0 {
                        return uart.write_line("bt: nothing heard yet, run `bt scan` first");
                    }
                    if i == 0 || i > heard {
                        return uart.write_line(&alloc::format!(
                            "bt: no #{i} in the list, `bt devices` shows #1 to #{heard}"
                        ));
                    }
                }
            }
            let Some(addr) = toks.get(1).and_then(|s| parse_addr(s)) else {
                return uart
                    .write_line("bt: usage bt connect <aa:bb:cc:dd:ee:ff | #n from `bt devices`>");
            };
            match svc::connect(&addr, false) {
                Ok(c) => uart.write_line(&alloc::format!(
                    "bt: connected, connection {c} ({})",
                    addr_text(&addr)
                )),
                Err(BtError::Timeout) => uart.write_line("bt: the device did not answer in 10 s"),
                Err(e) => fail(uart, e),
            }
        }
        "disconnect" => match conn().map(svc::disconnect) {
            Some(Ok(())) => uart.write_line("bt: disconnected"),
            Some(Err(e)) => fail(uart, e),
            None => uart.write_line("bt: usage bt disconnect <c>"),
        },
        "pair" => {
            let Some(c) = conn() else {
                return uart.write_line("bt: usage bt pair <c> --by <admin> <password> <code>");
            };
            if agent {
                uart.write_line("bt: pairing ...");
                return pairing_result(uart, c, svc::pair_by_app(c));
            }
            // Without a sign-in only a signed policy can allow it.
            let managed = !bt_policy::ask(|p| matches!(p, InForce::None));
            let id = if by.is_none() && managed {
                None
            } else {
                match admin(uart, local_console, by, "bluetooth/bond") {
                    Some(id) => Some(id),
                    None => return,
                }
            };
            uart.write_line("bt: pairing ...");
            pairing_result(uart, c, svc::pair(c, id));
        }
        "confirm" | "passkey" => {
            let (Some(c), Some(arg)) = (conn(), toks.get(2)) else {
                return uart
                    .write_line("bt: usage bt confirm <c> yes|no | bt passkey <c> <digits>");
            };
            // The agent answers only a pairing an app or it started, never
            // one a person started at the console.
            if agent && !svc::pairing_is_apps(c) {
                return uart.write_line("bt: no pairing is waiting for that answer");
            }
            let r = match (verb, *arg) {
                ("confirm", "yes") => svc::pair_answer(c, true, None),
                ("confirm", "no") => svc::pair_answer(c, false, None),
                ("passkey", d) if d.len() == 6 => match d.parse::<u32>() {
                    Ok(d) => svc::pair_answer(c, true, Some(d)),
                    Err(_) => Err(BtError::BadArgument),
                },
                _ => Err(BtError::BadArgument),
            };
            match r {
                Err(BtError::BadArgument) => {
                    uart.write_line("bt: no pairing is waiting for that answer")
                }
                r => pairing_result(uart, c, r),
            }
        }
        "forget" => {
            let Some(addr) = toks.get(1).and_then(|s| parse_addr(s)) else {
                return uart
                    .write_line("bt: usage bt forget <address> --by <admin> <password> <code>");
            };
            let Some(id) = admin(uart, local_console, by, "bluetooth/bond") else {
                return;
            };
            match svc::forget(&addr, id) {
                Ok(true) => uart.write_line("bt: pairing removed"),
                Ok(false) => uart.write_line("bt: no saved pairing for that address"),
                Err(e) => fail(uart, e),
            }
        }
        "services" => match conn().map(svc::services) {
            Some(Ok(list)) => {
                for s in list {
                    uart.write_line(&alloc::format!(
                        "bt: service {}..{}  {}{}",
                        s.start,
                        s.end,
                        uuid_text(&s.uuid),
                        uuid_name(&s.uuid)
                    ));
                }
            }
            Some(Err(e)) => fail(uart, e),
            None => uart.write_line("bt: usage bt services <c>"),
        },
        "chars" => {
            let Some(c) = conn() else {
                return uart.write_line("bt: usage bt chars <c> [start end]");
            };
            let start = num::<u16>(toks.get(2)).unwrap_or(1);
            let end = num::<u16>(toks.get(3)).unwrap_or(0xFFFF);
            match svc::characteristics(c, start, end) {
                Ok(list) => {
                    for ch in list {
                        uart.write_line(&alloc::format!(
                            "bt: value handle {}  {}{}  [{}]",
                            ch.value,
                            uuid_text(&ch.uuid),
                            uuid_name(&ch.uuid),
                            props_text(ch.props)
                        ));
                    }
                }
                Err(e) => fail(uart, e),
            }
        }
        "descs" => {
            let (Some(c), Some(start), Some(end)) =
                (conn(), num::<u16>(toks.get(2)), num::<u16>(toks.get(3)))
            else {
                return uart.write_line("bt: usage bt descs <c> <start> <end>");
            };
            match svc::descriptors(c, start, end) {
                Ok(list) => {
                    for (h, u) in list {
                        uart.write_line(&alloc::format!(
                            "bt: handle {h}  {}{}",
                            uuid_text(&u),
                            uuid_name(&u)
                        ));
                    }
                }
                Err(e) => fail(uart, e),
            }
        }
        "read" => {
            let (Some(c), Some(h)) = (conn(), num::<u16>(toks.get(2))) else {
                return uart.write_line("bt: usage bt read <c> <handle>");
            };
            match svc::read(c, h) {
                Ok(v) => {
                    uart.write_line(&alloc::format!("bt: handle {h}: {} bytes", v.len()));
                    if agent_value_withheld(uart, agent) {
                        return;
                    }
                    show_value(uart, "bt: ", &v);
                }
                Err(e) => fail(uart, e),
            }
        }
        "write" | "subscribe" => {
            let (Some(c), Some(h)) = (conn(), num::<u16>(toks.get(2))) else {
                return uart.write_line(
                    "bt: usage bt write <c> <handle> <hex> | bt subscribe <c> <handle> [off]",
                );
            };
            let data = if verb == "subscribe" {
                // The notification switch: 1 = notify, 0 = off.
                Some(alloc::vec![(toks.get(3) != Some(&"off")) as u8, 0])
            } else {
                toks.get(3).and_then(|s| parse_hex(s))
            };
            let Some(data) = data else {
                return uart.write_line("bt: the value is hex, two digits a byte");
            };
            match svc::write(c, h, &data) {
                Ok(()) => uart.write_line(&alloc::format!(
                    "bt: handle {h}: {} bytes written",
                    data.len()
                )),
                Err(e) => fail(uart, e),
            }
        }
        "notes" => {
            let want = conn();
            let mut n = 0;
            // Asked before one is taken: a withheld notification stays.
            if agent_value_withheld(uart, agent) {
                return;
            }
            while let Some((c, h, data)) = svc::take_note(want) {
                show_value(
                    uart,
                    &alloc::format!("bt: connection {c} handle {h}: "),
                    &data,
                );
                n += 1;
                if n == 64 {
                    break;
                }
            }
            uart.write_line(&alloc::format!("bt: {n} notifications"));
        }
        _ => {
            for l in USAGE {
                uart.write_line(l);
            }
        }
    }
}
