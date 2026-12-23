//! Access tokens from the hospital's SMART authorization server: glue
//! (2026-12-23) over the pure leaves `smart_rs` and `smart_sig`.
//!
//! THE FILE.  An operator uploads `INCOMING` and its `.sig`; `load` (console,
//! Admin) checks the `ConfigVerify` signature, bound to that path, and keeps
//! the body in `DIR`, where only the kernel writes
//! (`fs_write_policy::KERNEL_ONLY_WRITE_DIRS`).  That copy is what runs and
//! what the boot reads.  The upload folder is never read at any other time,
//! so nobody can stop reads, or reopen certificate-only access, by writing
//! or deleting there.
//!
//! FAIL CLOSED.  A copy that is there and cannot be read or parsed refuses
//! every patient-data read (503) until an Admin loads or removes one.  So
//! does a boot whose volume did not mount: the RAM store it runs on holds no
//! file, which says nothing about the file on the volume (branch review
//! 2026-12-23); and a mount that may have lost files, when ours is missing.  `remove` is then the Admin's word that certificates are
//! enough; it lasts until the next boot.
//!
//! WHAT IS RECORDED.  A refusal: one `MED_STREAM` row naming the reason, with
//! the client's place in the file (from 1; 0 = not named).  A granted
//! request: the client's id in the structured log and, for a person's token,
//! eight bytes of SHA-256 over issuer and `sub`, which the site can match
//! against its own server's log.  That is a pseudonym, not anonymous data.
//! Never the token or a part of it, `sub`, a name or a search value.
//!
//! LOCK.  `STATE` is held for memory work and the signature check, never
//! across a file call or a log line, so the request handler can always take
//! it.

use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;
use spin::Mutex;

use super::audit::{audit_log, AuditAction, AuditResult};
use super::fs::{self, FsError};
use super::smart_rs::{self, Conf, FileState, Gate, Reason};
use super::{crypto, https, logging, med_chan_svc, metrics, security, signed_conf, smart_sig};

pub const INCOMING: &str = "/var/nxsmart/incoming/smart.conf";
const DIR: &str = "/etc/agentic/medical/smart";
const INSTALLED: &str = "/etc/agentic/medical/smart/smart.conf";
/// Highest `seq` ever installed, in decimal, twice: one damaged copy must
/// not block every later load.  Both survive `remove`.
const SEQ: [&str; 2] = [
    "/etc/agentic/medical/smart/seq",
    "/etc/agentic/medical/smart/seq2",
];

enum Installed {
    None,
    Valid(Conf),
    Damaged,
    /// The volume did not mount this boot, or may have lost files.
    Unknown,
}

struct State {
    file: Installed,
    last_refusal: Option<Reason>,
}

static STATE: Mutex<State> = Mutex::new(State {
    file: Installed::None,
    last_refusal: None,
});

/// TEST ONLY (`fault inject smart-no-clock|smart-clock-ok`).
#[cfg(feature = "fault-injection")]
static NO_CLOCK: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
#[cfg(feature = "fault-injection")]
pub fn fault_no_clock(on: bool) {
    NO_CLOCK.store(on, core::sync::atomic::Ordering::Relaxed);
}

/// TEST ONLY (`fault inject smart-seq-damage`): spoil the first copy.
#[cfg(feature = "fault-injection")]
pub fn fault_damage_seq() -> bool {
    fs::upsert_file_path(SEQ[0], b"?").is_ok()
}

fn now() -> Option<u64> {
    #[cfg(feature = "fault-injection")]
    if NO_CLOCK.load(core::sync::atomic::Ordering::Relaxed) {
        return None;
    }
    super::wallclock::now_unix_secs()
}

/// `Ok(None)` = there is no such file; any other trouble is an error.
fn read(path: &str, cap: usize) -> Result<Option<Vec<u8>>, ()> {
    let size = match fs::stat_path(path) {
        Ok((_, size)) => usize::try_from(size).map_err(|_| ())?,
        Err(FsError::NotFound) => return Ok(None),
        Err(_) => return Err(()),
    };
    if size > cap {
        return Err(());
    }
    let mut buf = alloc::vec![0u8; size];
    let n = fs::read_file_path(path, &mut buf).map_err(|_| ())?;
    buf.truncate(n);
    Ok(Some(buf))
}

/// Called with the saved switches at boot.
pub fn boot_restore() {
    let unmounted = fs::persistence_degraded().is_some()
        || matches!(fs::stat_path("/"), Err(FsError::NotInitialized));
    let file = if unmounted {
        Installed::Unknown
    } else {
        match read(INSTALLED, smart_rs::CONF_MAX) {
            // A power cut inside a checkpoint: the volume mounts, but older
            // files may be missing from it.
            Ok(None) if fs::mount_outcome() == fs::MountOutcome::MountedIncompleteCheckpoint => {
                Installed::Unknown
            }
            Ok(None) => Installed::None,
            Ok(Some(body)) => {
                smart_rs::parse_conf(&body).map_or(Installed::Damaged, Installed::Valid)
            }
            Err(()) => Installed::Damaged,
        }
    };
    STATE.lock().file = file;
}

/// `medstream smart load`: check the uploaded pair and install it.  `Err`
/// leaves the installed file in use.  The Admin sign-in is the caller's.
pub fn load() -> Result<u64, String> {
    let body = signed_conf::load_verified_with_cap(
        INCOMING,
        security::KeyRole::ConfigVerify,
        smart_rs::CONF_MAX,
    )
    .map_err(|e| alloc::format!("{INCOMING}: {}", e.as_str()))?;
    let refuse = |e: smart_rs::ConfError| alloc::format!("{}: {}", e.code(), e.message());
    let conf = smart_rs::parse_conf(&body).map_err(refuse)?;
    // A key that cannot be used is named now, not by every later token.
    if !conf.keys.iter().all(smart_sig::key_works) {
        return Err(refuse(smart_rs::ConfError::SigningKey));
    }

    let installed = match &STATE.lock().file {
        Installed::Valid(c) => Some(c.seq),
        _ => None,
    };
    let highest = smart_rs::highest_seq(&SEQ.map(|p| read(p, 32)), installed)
        .ok_or("the highest installed number cannot be read")?;
    if conf.seq < highest {
        return Err(refuse(smart_rs::ConfError::Seq));
    }
    for d in ["/etc", "/etc/agentic", "/etc/agentic/medical", DIR] {
        // Usually there already; a real failure shows in the writes below.
        let _ = fs::create_dir_path(d);
    }
    // The number first: a power cut in between leaves the old file in use
    // and the same load still possible.
    let seq = conf.seq;
    let number = alloc::format!("{seq}\n");
    let saved = fs::upsert_file_path(SEQ[0], number.as_bytes())
        .and_then(|_| fs::upsert_file_path(SEQ[1], number.as_bytes()))
        .and_then(|_| fs::upsert_file_path(INSTALLED, &body));
    if let Err(e) = saved {
        return Err(alloc::format!("not saved ({})", fs::fs_error_name(e)));
    }
    STATE.lock().file = Installed::Valid(conf);
    Ok(seq)
}

/// `medstream smart remove`: the only way back to no file.
pub fn remove() -> Result<(), &'static str> {
    match fs::delete_path(INSTALLED) {
        Ok(()) => {}
        Err(FsError::NotFound) => {
            if matches!(STATE.lock().file, Installed::None) {
                return Err("no settings file is installed");
            }
        }
        // No file system at all: only the state in RAM can be cleared.
        Err(FsError::NotInitialized) if matches!(STATE.lock().file, Installed::Unknown) => {}
        Err(_) => return Err("the settings file could not be removed; nothing changed"),
    }
    STATE.lock().file = Installed::None;
    Ok(())
}

#[must_use]
pub fn file_installed() -> bool {
    !matches!(STATE.lock().file, Installed::None)
}

/// Lines for `medstream status`.
#[must_use]
pub fn status_lines() -> Vec<String> {
    let (on, only) = med_chan_svc::smart_switches();
    let word = |b: bool| if b { "on" } else { "off" };
    let mut out = Vec::new();
    let s = STATE.lock();
    let file = match &s.file {
        Installed::None => "none",
        Installed::Valid(_) => "valid",
        Installed::Damaged => "damaged",
        Installed::Unknown => "unknown",
    };
    out.push(alloc::format!(
        "{:<10} {:<3} smart-only={} file={file} last-refusal={}",
        "smart",
        word(on),
        word(only),
        s.last_refusal
            .map_or("none", |r| r.resource().trim_start_matches("fhir/smart/"))
    ));
    if matches!(s.file, Installed::Unknown) {
        out.push(
            "           the volume did not mount or may have lost files: remote patient reads are refused; `medstream smart remove` allows them until the next boot"
                .into(),
        );
    }
    if let Installed::Valid(c) = &s.file {
        out.push(alloc::format!(
            "           seq={} issuer={} keys={} clients={}",
            c.seq,
            c.issuer,
            c.keys.len(),
            c.clients.len()
        ));
    }
    out
}

/// `f` over the settings, only while SMART is on and the file is valid.
fn with_live<T>(f: impl FnOnce(&Conf) -> T) -> Option<T> {
    if !med_chan_svc::smart_switches().0 {
        return None;
    }
    match &STATE.lock().file {
        Installed::Valid(c) => Some(f(c)),
        _ => None,
    }
}

/// `/.well-known/smart-configuration`, or `None` = 404.
#[must_use]
pub fn discovery() -> Option<Vec<u8>> {
    with_live(smart_rs::discovery)
}

/// (authorize, token) addresses for the CapabilityStatement.
#[must_use]
pub fn oauth_addresses() -> Option<(Option<String>, String)> {
    with_live(|c| (c.authorization_endpoint.clone(), c.token_endpoint.clone()))
}

/// A request that passed.
struct Passed {
    /// The client's id and who it speaks for; `None` = certificate only.
    token: Option<(String, Option<String>)>,
}

/// May this request read what it asks for?  `needs` = (type, by search), or
/// `None` for a request that will be refused without reading a store.
/// Called once per patient-data request, before any store is read.
pub fn admit(
    req: &https::HttpRequest,
    needs: Option<&[(&'static str, bool)]>,
    path: &'static str,
) -> Result<(), Reason> {
    let (on, only) = med_chan_svc::smart_switches();
    let (result, client) = {
        let s = STATE.lock();
        let file = match &s.file {
            Installed::None => FileState::None,
            Installed::Valid(c) => FileState::Valid(c),
            Installed::Damaged => FileState::Damaged,
            Installed::Unknown => FileState::Unknown,
        };
        let client = match (&s.file, &req.client_fp) {
            (Installed::Valid(c), Some(fp)) => c.client_of(fp),
            _ => None,
        };
        (decide(on, only, &file, req, needs), client)
    };
    match result {
        Ok(Passed { token: None }) => Ok(()),
        Ok(Passed {
            token: Some((id, person)),
        }) => {
            logging::log_auth(
                metrics::uptime_ticks(),
                &id,
                "smart-access",
                path,
                logging::LogOutcome::Success,
                person.as_deref().unwrap_or("service"),
            );
            Ok(())
        }
        Err(reason) => {
            STATE.lock().last_refusal = Some(reason);
            logging::log_auth(
                metrics::uptime_ticks(),
                "fhir-server",
                "smart-access",
                path,
                logging::LogOutcome::Denied,
                reason.resource(),
            );
            let place = client.and_then(|i| u32::try_from(i + 1).ok()).unwrap_or(0);
            audit_log(
                0,
                AuditAction::MedStream,
                reason.resource(),
                AuditResult::Denied,
                place,
            );
            Err(reason)
        }
    }
}

fn decide(
    on: bool,
    only: bool,
    file: &FileState<'_>,
    req: &https::HttpRequest,
    needs: Option<&[(&'static str, bool)]>,
) -> Result<Passed, Reason> {
    // The routes require a verified certificate, so this is always there;
    // if a route ever did not, no file could name the caller.
    let cert = req.client_fp.ok_or(Reason::NotListed)?;
    let client = match smart_rs::gate(on, only, file, &cert) {
        Gate::CertOnly => return Ok(Passed { token: None }),
        Gate::Refuse(r) => return Err(r),
        Gate::Token(i) => i,
    };
    let FileState::Valid(conf) = file else {
        return Err(Reason::Damaged);
    };
    let token = smart_rs::bearer(&req.headers)?;
    let grant = smart_rs::check_token(conf, client, &cert, token, now(), &smart_sig::verify)?;
    if !needs
        .unwrap_or(&[])
        .iter()
        .all(|(t, search)| grant.scopes.allows(t, *search))
    {
        return Err(Reason::Scope);
    }
    let id = conf
        .clients
        .get(client)
        .map(|c| c.id.clone())
        .unwrap_or_default();
    let person = grant.sub.map(|sub| pseudonym(&conf.issuer, &sub));
    Ok(Passed {
        token: Some((id, person)),
    })
}

/// First 8 bytes of SHA-256 over issuer, a newline and `sub`, in hex.
fn pseudonym(issuer: &str, sub: &str) -> String {
    let digest = crypto::sha256(alloc::format!("{issuer}\n{sub}").as_bytes());
    let mut out = String::from("person-");
    for b in digest.iter().take(8) {
        let _ = write!(out, "{b:02x}");
    }
    out
}
