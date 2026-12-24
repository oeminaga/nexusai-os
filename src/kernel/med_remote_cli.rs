//! `medical remote ...` (2026-12-23): the operator's side of reading from a
//! hospital's FHIR or HL7 server (`med_remote_svc`).
//!
//! The gate of `medical hl7 census` (received patient data), for the whole
//! verb: local console only, never an agent-origin line, never while console
//! output is intercepted.  Changing anything needs an Admin sign-in, reading
//! an Admin or Clinician.  A Clinician can open a session in which the agent
//! looks up (`med_agent_svc`).  Lines with a patient's value go out untee'd
//! (`write_echo`); a line with `--by` never reaches history or a model.

use super::audit::{audit_log, AuditAction, AuditResult};
use super::lab_ref;
use super::med_remote::{self as rules, Peer, Rt, Stored, Trust, Unread};
use super::med_remote_svc::{self as svc, Fail, Want, Who};
use super::rbac::Role;
use crate::drivers::uart::Uart;
use alloc::string::String;
use alloc::vec::Vec;

const USAGE: [&str; 13] = [
    "medical remote: read from a hospital's FHIR or HL7 server (values take no spaces)",
    "  status | list",
    "  on | off | remove <name> | key [renew]                     --by <admin> <password> <code>",
    "  agent on|off (agent look-ups in a clinician's session)     --by <admin> <password> <code>",
    "  session start [minutes]: ask the agent, until end           --by <clinician> <password> <code>",
    "  reset (settings that cannot be read)                       --by <admin> <password> <code>",
    "  add fhir <name> <https-url> client=<id> ca=<sha256>|leaf=<sha256> [scope=a,b] [token=<https-url>] --by ...",
    "  add hl7 <name> <host:port> ca=<sha256>|leaf=<sha256> [app=<x>] [facility=<x>] --by ...",
    "  test <server>                                              --by <user> <password> <code>",
    "  read <server> <Type>/<id> | read <server> <Type> <param>=<value> ...   --by ...",
    "  next <server>                                              --by ...",
    "  patient <server> id=|family=|given=|birth=YYYYMMDD|sex=    --by ...",
    "  Type: Patient, Encounter, Observation, ServiceRequest",
];

fn say(uart: &mut Uart, text: &str) {
    uart.write_line(&alloc::format!("medical remote: {text}"));
}

fn changed(user: u32, what: &'static str, ok: bool, name: &str) {
    let result = if ok {
        AuditResult::Success
    } else {
        AuditResult::Failure
    };
    let hash = super::crypto::crc32(name.as_bytes());
    audit_log(user, AuditAction::ConfigChange, what, result, hash);
}

pub fn handle(args: &[u8], uart: &mut Uart, local_console: bool) {
    let human = local_console
        && !super::python::script_origin_is_agent()
        && !crate::drivers::uart::is_intercept_active();
    if !human {
        audit_log(
            u32::MAX,
            AuditAction::MedStream,
            "remote/refused-origin",
            AuditResult::Denied,
            0,
        );
        say(uart, "refused - a person at the local console only");
        return;
    }
    let text = core::str::from_utf8(args).unwrap_or("");
    let toks: Vec<&str> = text.split_whitespace().collect();
    let (pos, by) = super::user_cli::split_by(&toks);
    match pos {
        [] | ["status" | "list"] => return list(uart),
        ["on" | "off" | "add" | "remove" | "key" | "reset" | "test" | "read" | "next"
        | "patient", ..]
        | ["agent", "on" | "off"]
        | ["session", "start", ..] => {}
        _ => {
            for l in USAGE {
                uart.write_line(l);
            }
            return;
        }
    }
    if by.is_none() {
        say(uart, "sign-in required: --by <user> <password> <code>");
        return;
    }
    let user = match super::user_cli::sign_in(by) {
        Ok(u) => u,
        Err(e) => {
            audit_log(
                u32::MAX,
                AuditAction::MedStream,
                "remote/refused-sign-in",
                AuditResult::Denied,
                0,
            );
            say(uart, e.message());
            return;
        }
    };
    let changes = matches!(
        pos,
        [
            "on" | "off" | "add" | "remove" | "key" | "reset" | "agent",
            ..
        ]
    );
    let may = match pos {
        // The clinician answers for what the agent reads.
        ["session", ..] => user.role == Role::Clinician,
        _ => user.role == Role::Admin || (!changes && user.role == Role::Clinician),
    };
    if !may {
        audit_log(
            user.id,
            AuditAction::MedStream,
            "remote/refused-role",
            AuditResult::Denied,
            0,
        );
        say(
            uart,
            &alloc::format!("refused - role {} may not", user.role.as_str()),
        );
        return;
    }
    if let ["session", "start", words @ ..] = pos {
        super::med_agent_svc::start(words, user.id, uart);
    } else if changes {
        change(pos, user.id, uart);
    } else if let Err(e) = read(pos, Who::Person(user.id), uart) {
        say(uart, &e.message());
    }
}

/// Why the saved settings or keys are not in use.
fn unreadable(uart: &mut Uart) {
    let (settings, keys) = svc::stored();
    if settings == Stored::Unmounted || keys == Stored::Unmounted {
        return say(uart, svc::unread_text(Unread::Unmounted));
    }
    if settings == Stored::Unreadable {
        say(uart, svc::unread_text(Unread::Settings));
    }
    if keys == Stored::Unreadable {
        say(uart, svc::unread_text(Unread::Keys));
    }
    if svc::keys_unsaved() {
        say(uart, &unsaved_text("medical remote"));
    }
}

fn list(uart: &mut Uart) {
    let servers = svc::servers();
    say(
        uart,
        &alloc::format!(
            "{}, {} server(s), read-only, agent look-ups {}",
            if svc::is_on() { "on" } else { "off" },
            servers.len(),
            if svc::agent_on() { "on" } else { "off" }
        ),
    );
    unreadable(uart);
    for s in &servers {
        let (host, port) = s.endpoint();
        let (how, pin) = match s.trust {
            Trust::Ca(f) => ("ca", rules::hex(&f[..8])),
            Trust::Leaf(f) => ("leaf", rules::hex(&f[..8])),
        };
        let extra = match &s.peer {
            Peer::Fhir { client, scope, .. } => alloc::format!("client={client} scope={scope}"),
            Peer::Hl7 { app, facility, .. } => alloc::format!("app={app} facility={facility}"),
        };
        uart.write_line(&alloc::format!(
            "  {:<12} {:<4} {host}:{port} {how}={pin}.. {extra}",
            s.name,
            s.kind()
        ));
    }
}

fn change(pos: &[&str], user: u32, uart: &mut Uart) {
    let done = |uart: &mut Uart, what, name: &str, r: Result<(), &'static str>, text: &str| {
        changed(user, what, r.is_ok(), name);
        say(uart, r.err().unwrap_or(text));
    };
    match pos {
        ["on"] => done(uart, "medical/remote-switch", "on", svc::set_on(true), "on"),
        ["off"] => done(
            uart,
            "medical/remote-switch",
            "off",
            svc::set_on(false),
            "off",
        ),
        ["agent", "on"] => done(
            uart,
            "medical/remote-agent",
            "on",
            svc::set_agent(true),
            "agent look-ups on, in a clinician's session only",
        ),
        ["agent", "off"] => done(
            uart,
            "medical/remote-agent",
            "off",
            svc::set_agent(false),
            "agent look-ups off",
        ),
        ["add", words @ ..] => match rules::parse_server(words) {
            Err(e) => say(uart, e.as_str()),
            Ok(s) => {
                let name = s.name.clone();
                let r = svc::add(s);
                done(uart, "medical/remote-servers", &name, r, "server added");
            }
        },
        ["remove", name] => {
            let r = match svc::remove(name) {
                Ok(true) => Ok(()),
                Ok(false) => Err("no such server"),
                Err(e) => Err(e),
            };
            done(uart, "medical/remote-servers", name, r, "server removed");
        }
        ["reset"] => {
            let r = svc::reset();
            let text = "settings are empty and reading is off; enter the servers again";
            done(uart, "medical/remote-reset", "reset", r, text);
        }
        ["key"] => key(false, user, uart),
        ["key", "renew"] => key(true, user, uart),
        _ => say(uart, "usage: medical remote help"),
    }
}

/// The public halves, for the hospital to register.
fn key(renew: bool, user: u32, uart: &mut Uart) {
    let k = match svc::public_keys(renew) {
        Ok(k) => k,
        Err(e) => return say(uart, &e.message()),
    };
    if k.written {
        changed(user, "medical/remote-key", k.saved, "key");
    }
    show_keys(uart, "medical remote", &k);
}

/// Shown until the keys are in the file; also for `medical send`.
pub(super) fn unsaved_text(verb: &str) -> alloc::string::String {
    alloc::format!(
        "the keys are NOT saved: a restart loses them; do not register them yet, try again: {verb} key --by ..."
    )
}

/// The key set and the certificate; also for `medical send` (2026-12-23),
/// whose keys are its own.
pub(super) fn show_keys(uart: &mut Uart, verb: &str, k: &svc::PublicKeys) {
    let say = |uart: &mut Uart, text: &str| uart.write_line(&alloc::format!("{verb}: {text}"));
    if k.fresh {
        say(uart, "new keys made");
    }
    if !k.saved {
        say(uart, &unsaved_text(verb));
    } else if k.written {
        say(uart, "keys saved; the hospital must register these");
    }
    say(uart, "FHIR: public key set (JWKS) for the client id");
    uart.write_line(&k.jwks);
    say(
        uart,
        "TLS client certificate (HL7, and FHIR servers that ask for one)",
    );
    uart.write_line("-----BEGIN CERTIFICATE-----");
    let b64 = super::https_client::base64_encode(&k.cert);
    for l in b64.as_bytes().chunks(64) {
        uart.write_line(core::str::from_utf8(l).unwrap_or(""));
    }
    uart.write_line("-----END CERTIFICATE-----");
}

fn pairs<'a>(words: &[&'a str]) -> Result<Vec<(&'a str, &'a str)>, Fail> {
    words
        .iter()
        .map(|w| {
            w.split_once('=')
                .ok_or(Fail::Refused(rules::Refused::Param))
        })
        .collect()
}

/// Holds a patient's values.
pub(super) fn patient_line(p: &super::hl7_msg::Patient) -> alloc::string::String {
    let k = p.key();
    let v = super::med_remote::no_label;
    alloc::format!(
        "id={} authority={} family={} given={} birth={} sex={}",
        v(k.id.show()),
        v(k.authority.show()),
        v(p.family.show()),
        v(p.given.show()),
        v(p.birth.show()),
        v(p.sex.show())
    )
}

fn read(pos: &[&str], who: Who, uart: &mut Uart) -> Result<(), Fail> {
    let show = |uart: &mut Uart, line: &str| {
        // VALUES: untee'd.
        uart.write_echo(b"  ");
        uart.write_echo(line.as_bytes());
        uart.write_echo(b"\r\n");
    };
    let answer = match pos {
        ["test", server] => {
            let ok = svc::test(server, who)?;
            say(uart, ok);
            return Ok(());
        }
        ["patient", server, words @ ..] => {
            let found = svc::patients(server, &pairs(words)?, who)?;
            say(
                uart,
                &alloc::format!(
                    "{} patient(s){}",
                    found.patients.len(),
                    if found.more {
                        "; there are more - narrow the search"
                    } else {
                        ""
                    }
                ),
            );
            for p in &found.patients {
                show(uart, &patient_line(p));
            }
            return Ok(());
        }
        ["next", server] => svc::fhir(server, &Want::Next, who)?,
        ["read", server, what, words @ ..] => {
            let (rt, id) = match what.split_once('/') {
                Some((rt, id)) => (rt, Some(id)),
                None => (*what, None),
            };
            let rt = Rt::from_name(rt).ok_or(rules::Refused::ResourceType)?;
            match id {
                Some(id) if words.is_empty() => svc::fhir(server, &Want::Read(rt, id), who)?,
                Some(_) => return Err(rules::Refused::Param.into()),
                None => svc::fhir(server, &Want::Search(rt, &pairs(words)?), who)?,
            }
        }
        _ => {
            say(uart, "usage: medical remote help");
            return Ok(());
        }
    };
    say(
        uart,
        &alloc::format!(
            "{} record(s){}",
            answer.page.lines.len(),
            if answer.page.next.is_some() {
                "; more: medical remote next <server>"
            } else {
                ""
            }
        ),
    );
    for l in &answer.page.lines {
        show(uart, l);
    }
    if lab_ref::needs_notice(answer.page.lines.iter().map(String::as_str)) {
        show(uart, lab_ref::NOTICE);
    }
    Ok(())
}
