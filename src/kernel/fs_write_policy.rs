//! Operator filesystem ACL (2026-10-20, operator directive: "set
//! permission at file and folder levels").  The pure matching engine lives
//! here (host-tested); the persisted store, audit rows and CLI verb live in
//! `kernel::fs_acl` (`acl list|set|remove`, `/etc/agentic/fs_acl.conf`).
//!
//! Semantics:
//!   * Each entry maps a path PREFIX (a file or a folder) to an
//!     [`Access`] level: `deny` (no read, no write), `ro` (read only),
//!     `rw` (read + write).
//!   * The LONGEST matching prefix wins — a specific file entry overrides
//!     the folder it sits in; on equal length the later entry wins
//!     (that is how operator entries override the built-in defaults).
//!   * No match at all ⇒ `ro` (reads are free by default, writes denied).
//!
//! The built-in defaults reproduce the 2026-10-20 fixed policy: the
//! operator data roots are `rw`, everything else falls through to `ro`.
//!
//! This gates OPERATOR paths only (console verbs + SFTP).  Kernel-internal
//! writers never pass through here: OTA writes its slots via `ota.rs`, the
//! prompt store and agent registry write `/etc/agentic` through their own
//! encrypted, audited channels, the audit chain appends its own log, and
//! the pip module store writes its fixed directory.
//!
//! Compliance: SOC 2 CC6.1 (least privilege), CC8.1 / ISO 27001 A.8.32
//! (change management travels the audited `acl` verb, not ad-hoc writes),
//! IEC 62304 §5.5.

use alloc::string::String;
use alloc::vec::Vec;

/// Per-prefix access level.  Order matters for the tie-break: see
/// [`effective_access`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    Deny,
    Ro,
    Rw,
}

impl Access {
    pub fn label(self) -> &'static str {
        match self {
            Access::Deny => "deny",
            Access::Ro => "ro",
            Access::Rw => "rw",
        }
    }
}

/// Parse an access token (`ro`/`rw`/`deny`) — public for the `fs acl`
/// verb; the ACL line parser uses it too.
pub fn access_parse(tok: &str) -> Option<Access> {
    match tok {
        "deny" => Some(Access::Deny),
        "ro" => Some(Access::Ro),
        "rw" => Some(Access::Rw),
        _ => None,
    }
}

/// One ACL line: `<access> <path-prefix>`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AclEntry {
    pub access: Access,
    pub prefix: String,
}

/// The built-in default entries.  Every folder prefix ends in '/', so
/// `starts_with` cannot confuse `/var` with `/varx` — component-boundary
/// safety is structural.  `/agent-chat.py` is the generated-script
/// persistence target the synthesis flow re-runs; `/videos/` is the media
/// upload staging root (`make video-push-play` over SFTP).
pub const DEFAULT_ACL: &[(&str, &str)] = &[
    ("rw", "/var/"),
    ("rw", "/rec/"),
    ("rw", "/sandbox/"),
    ("rw", "/opt/nxskills/"),
    // Wasm app store (2026-11-04): `<name>.wasm` + signed `<name>.nsmf`.
    // Writable so apps can be copied on; capabilities still come only from
    // the signature (SBX-001), never from being able to write the file.
    ("rw", "/opt/nxapps/"),
    // Signed EL0 driver packages (2026-12-02): upload is only staging; every
    // install still requires an NSMF signature and descriptor-scoped grant.
    ("rw", "/opt/nxdrivers/"),
    // Device-trained JSON and signed host-exported sklearn pipelines. Upload
    // is staging only: host-origin loads still require NXSC ConfigVerify.
    ("rw", "/opt/nxmodels/"),
    ("rw", "/videos/"),
    ("rw", "/agent-chat.py"),
    // degraded-review m-11 (2026-11-27): directories the mount re-attaches
    // from a detached cycle land here (`fs::reattach_detached`); a `deny`
    // the operator had set on their ORIGINAL path does not follow them, so
    // they are not readable by default either.  The operator opens it
    // deliberately to review / clean up: `fs acl set /lost+found/ ro|rw`.
    ("deny", "/lost+found/"),
];

/// The effective access for `path` over `entries` (defaults included by
/// the caller via [`default_entries`]): longest matching prefix wins; a
/// later entry beats an earlier one of the same length; no match ⇒ Ro.
///
/// Match rule: a prefix ending in '/' is a FOLDER prefix (plain
/// `starts_with`).  Any other prefix is a FILE entry — it matches the
/// exact path, or the path as a folder at a component boundary
/// (`/etc` covers `/etc/x` but never `/etcx`); this is what keeps the
/// `/agent-chat.py` file entry from also matching `/agent-chat.py.bak`.
///
/// The file system takes `/var//x` for `/var/x`, so the rules do too
/// (2026-12-25: a `deny` was passed that way).
///
/// A `deny` or `ro` FOLDER prefix also covers the folder's own name
/// (`/var/ward` for `deny /var/ward/`): with the name open, `mv` took the
/// folder out from under its rule.  An `rw` one does not - `rw /var/` never
/// lets anyone rename `/var` - and neither does an entry a later one of the
/// same prefix replaces.
pub fn effective_access(entries: &[AclEntry], path: &str) -> Access {
    let plain = collapsed(path);
    let path = plain.as_str();
    let mut best: Option<usize> = None;
    for (i, e) in entries.iter().enumerate() {
        let p = e.prefix.as_str();
        let hit = if let Some(name) = p.strip_suffix('/') {
            path.starts_with(p)
                || (path == name
                    && e.access != Access::Rw
                    && !entries[i + 1..]
                        .iter()
                        .any(|later| later.prefix == e.prefix))
        } else {
            path == p
                || (path.len() > p.len() && path.starts_with(p) && path.as_bytes()[p.len()] == b'/')
        };
        if hit {
            match best {
                None => best = Some(i),
                // `>=`: later equal-length entry overrides (operator rules
                // are appended after the defaults).
                Some(b) if e.prefix.len() >= entries[b].prefix.len() => best = Some(i),
                _ => {}
            }
        }
    }
    best.map_or(Access::Ro, |i| entries[i].access)
}

/// True when a rule applies inside the folder `dir`, or is the folder form of
/// `dir` itself.  Rules are path prefixes, so a folder that moves carries its
/// files out from under them, and one that moves ONTO such a name puts files
/// under rules they were never checked against.  SFTP refused both since
/// 2026-12-08; every rename site does since 2026-12-25
/// (`fs_acl::folder_move_refused`).
pub fn rule_inside(entries: &[AclEntry], dir: &str) -> bool {
    let mut base = canonical(dir);
    if base != "/" {
        base.push('/');
    }
    // The copies in `/export` follow the rules of `/rec` (`copy_of_closed`).
    let holds_copies = "/export/".starts_with(&base);
    entries.iter().any(|e| {
        let closes_recordings = e.access == Access::Deny
            && ("/rec/".starts_with(&e.prefix) || e.prefix.starts_with("/rec/"));
        e.prefix.starts_with(&base) || (holds_copies && closes_recordings)
    }) || KERNEL_ONLY_WRITE_DIRS.iter().any(|d| d.starts_with(&base))
}

/// Segment-level hygiene: dot segments and control bytes are rejected
/// outright (the SFTP path normalizer does not resolve `..`; the console
/// resolver does, but the check is cheap).  Same rule as the python
/// sandbox's `path_is_safe`.
fn path_segments_clean(path: &str) -> bool {
    if path.bytes().any(|b| b < 0x20) {
        return false;
    }
    !path.split('/').any(|seg| seg == "." || seg == "..")
}

/// The renewed TLS identity certificate (`device_identity::RENEWED_CERT_PATH`
/// is this constant — one spelling for the writer and the gate).
pub const TLS_IDENTITY_CERT_PATH: &str = "/etc/agentic/tls_identity_cert.der";

/// Files only the kernel may touch, whatever the operator ACL says (device
/// users, 2026-11-16 review #7): the user store holds wrapped TOTP secrets
/// and password hashes, and DELETING it re-opens the first-admin bootstrap.
/// USB export (2026-11-16): the export manifest (the sha256 the audit rows
/// cite, and what may leave) and the site settings (plain mode is a
/// recorded, MFA-approved decision) are kernel-written too. Certificate
/// bundle state is anti-rollback/revocation evidence: operator replacement,
/// deletion or an ancestor-directory rename must never lower its floors.
/// The renewed TLS identity certificate (Plan D Task 3, 2026-11-26) is
/// adopted only from a verified bundle; an operator write could plant a
/// certificate the board then serves, so it is kernel-only too (reads are
/// refused like the bundle files', although it holds no secret).
pub const KERNEL_ONLY_PATHS: &[&str] = &[
    "/etc/agentic/users.db",
    "/etc/agentic/export.db",
    "/etc/agentic/usb_export.conf",
    "/etc/agentic/cert_bundle.bin",
    "/etc/agentic/cert_bundle.state",
    TLS_IDENTITY_CERT_PATH,
    // The redundancy group key (2026-12-09): one key opens every member's
    // frames - never operator-readable (console, SFTP, Python).
    "/etc/agentic/group/key.bin",
    // Bluetooth bonds (2026-12-19): long-term link keys.  A reader of this
    // file can decrypt and impersonate every paired device.
    "/etc/agentic/bt/bonds.db",
    // The saved Wi-Fi network with its password (2026-12-28,
    // `wifi_saved::PATH`): written by a typed `wifi connect` that joined.
    "/etc/agentic/wifi.conf",
    // Keys the device signs in with at a hospital's servers (2026-12-23).
    "/etc/agentic/medical/remote_key.bin",
    // The same for `medical send`: own keys, because permission to read is
    // never permission to send (2026-12-23).
    "/etc/agentic/medical/send_key.bin",
    // The hourly counts of apps and the agent (2026-12-24): an edit would be a
    // new allowance, and it tells when patients' records were asked for.
    "/etc/agentic/medical/limits.db",
];

/// Folders of which everything is as closed as [`KERNEL_ONLY_PATHS`].  Saved
/// states of apps (2026-12-25): they may hold patient data, and only the app
/// that saved one gets it back.
pub const KERNEL_ONLY_DIRS: &[&str] = &["/etc/agentic/appstate"];

/// Files only the kernel writes (reads stay open).  `/etc/agentic/iolog.conf`
/// (2026-12-09 security review): the interaction-log level and channels
/// decide whether content is captured at all; only the Admin-signed-in
/// `log io config` verb may change them, never a console `write`, SFTP or
/// Python.
pub const KERNEL_ONLY_WRITE_FILES: &[&str] = &[
    "/etc/agentic/iolog.conf",
    "/etc/agentic/startup.conf",
    // Who keeps SSH while the agent has it closed (2026-12-26): only `fw
    // ssh-allow` at the local console writes it.
    "/etc/agentic/ssh_allow.conf",
    // Typed server pins (2026-12-28, `server_pin_saved::PATH`): a line here
    // makes outbound TLS trust a server; only a typed `server-pin` writes it.
    "/etc/agentic/server-pins.saved",
    // Remote medical servers (2026-12-23): an entry is the permission to
    // connect and holds the certificate pin; only `medical remote` writes it.
    "/etc/agentic/medical/remote.conf",
    // Destinations, device labels and `utc-offset` of `medical send`
    // (2026-12-23): an edit could send a patient's results elsewhere.
    "/etc/agentic/medical/send.conf",
    // Which app may ask or send at which server (2026-12-24): a line here is
    // an Admin's approval; only `medical app` writes it.
    "/etc/agentic/medical/apps.conf",
    // Agent loop settings (2026-12-17): mode and budgets change what an
    // agent may do unattended; only `agent loop mode|budget` writes them.
    "/etc/agentic/loop.conf",
    // Device management (2026-12-13): the replay state and the report the
    // server reads are the kernel's own words.
    "/etc/agentic/mdm.state",
    "/etc/agentic/mdm.state.copy",
    "/var/nxmdm/report.txt",
    // The hash chain of the audit trail (2026-12-24, UCF LOG-003): its links
    // show a change, they do not stop one, and a whole file can be removed.
    // The format mark is with them because the boot changes files when it is
    // gone, which drops the older one.
    "/var/log/audit.chain",
    "/var/log/audit.chain.prev",
    "/var/log/audit.seed",
    "/var/log/audit.format",
];

/// Folders only the kernel writes into (reads stay open: nothing in them
/// is secret).  `/etc/agentic/packages` holds installed agent packages
/// (2026-12-06): the `signed/` half is trusted at boot BECAUSE the install
/// verb checked a signature and an Admin sign-in before writing it, so no
/// operator write — console, SFTP or Python, under any ACL entry — may put
/// a file there (security review 2026-12-06).
/// `/etc/agentic/group` (2026-12-09): the redundancy group's stored vote and
/// log; an operator edit could make a member vote twice in one term.
pub const KERNEL_ONLY_WRITE_DIRS: &[&str] = &[
    "/etc/agentic/packages",
    "/etc/agentic/group",
    // Local playbooks (2026-12-17): written only by `agent playbook save`.
    "/etc/agentic/playbooks",
    // Bluetooth switch and bonds (2026-12-19): written only by `bt on|off`
    // (Admin) and by a pairing the Admin started; since 2026-12-29 also the
    // signed policy, written only from a management profile.
    "/etc/agentic/bt",
    // SMART settings (2026-12-23): `medstream smart load` checked the
    // signature and an Admin sign-in before it wrote the file here, and the
    // boot trusts it for that reason.  Deleting it would reopen
    // certificate-only reads for the clients it names.
    "/etc/agentic/medical/smart",
];

/// `//` collapsed, trailing `/` dropped (root stays `/`).
fn canonical(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for seg in path.split('/').filter(|s| !s.is_empty()) {
        out.push('/');
        out.push_str(seg);
    }
    if out.is_empty() {
        out.push('/');
    }
    out
}

/// An absolute path with `//` collapsed and one trailing `/` kept.
pub fn collapsed(path: &str) -> String {
    if !path.starts_with('/') {
        return String::from(path);
    }
    let mut plain = canonical(path);
    if path.ends_with('/') && plain != "/" {
        plain.push('/');
    }
    plain
}

/// Parent folder of an absolute path (`/var/t/a.txt` -> `/var/t`, `/x` ->
/// `/`); `None` for relative, root, empty or trailing-slash paths.  Used by
/// the writable `open()` pre-flight (`python::nexusai_fs_write_precheck`).
pub fn parent_dir(path: &str) -> Option<&str> {
    if !path.starts_with('/') || path.len() < 2 || path.ends_with('/') {
        return None;
    }
    let i = path.rfind('/')?;
    Some(if i == 0 { "/" } else { &path[..i] })
}

/// True when `path` IS a kernel-only file (blocks reads and writes).
pub fn kernel_only_path(path: &str) -> bool {
    let c = canonical(path);
    KERNEL_ONLY_PATHS.iter().any(|k| c == *k)
        || KERNEL_ONLY_DIRS.iter().any(|d| {
            c.strip_prefix(d)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        })
}

/// True when `path` is a kernel-only file or one of its ancestor folders —
/// a write there (mv, rm -r, rmdir) would remove the protected file.
fn kernel_only_write_target(path: &str) -> bool {
    let c = canonical(path);
    let within = |outer: &str, inner: &str| {
        inner == outer
            || (inner.starts_with(outer) && inner.as_bytes().get(outer.len()) == Some(&b'/'))
    };
    c == "/"
        // Also below the name: `mkdir <file>/x` makes a folder of that name
        // while the file is not there (2026-12-25).
        || KERNEL_ONLY_PATHS
            .iter()
            .chain(KERNEL_ONLY_WRITE_FILES)
            .any(|k| within(&c, k) || within(k, &c))
        // The folder, anything inside it, and any ancestor (mv / rm -r of
        // an ancestor would move or remove it).
        || KERNEL_ONLY_WRITE_DIRS
            .iter()
            .chain(KERNEL_ONLY_DIRS)
            .any(|d| within(d, &c) || within(&c, d))
}

/// Where the programs an operator launches by name live (security review
/// 2026-12-13).  `app run <name>` and an example's bare name run
/// `/sandbox/<name>/main.py` or `/opt/nxapps/<name>.wasm` at OPERATOR
/// origin, and both folders are `rw`, so a script acting for the agent
/// could write the file an operator then runs with rights the agent does
/// not have.  True for a path whose mutation changes such a program:
///
/// - any Python source or bytecode file (`.py`, `.mpy`) and `app.profile` under `/sandbox`, at
///   any depth, and `/sandbox` itself.  Not `main.py` alone (push review
///   2026-12-13): an app may `import` a module that lies next to it, so a
///   planted `helper.py` is as much the app's code as `main.py` is;
/// - `/opt/nxapps` and everything in it (modules and `.nsmf` manifests);
/// - `/` and `/opt` (a rename of an ancestor carries the store away);
/// - `/var/nxmdm` and everything in it, and `/var` itself (not a program,
///   but a signed management profile is acted on like one);
/// - `/var/nxsmart` (2026-12-23): the signed SMART settings an Admin is about
///   to install.
///
/// An app's DATA files (`/sandbox/<name>/notes.txt`) are not matched: an
/// agent-run script may still write those.  The suffix is compared without
/// case, so `MAIN.PY` is not a way around.
#[must_use]
pub fn app_program_target(path: &str) -> bool {
    let c = canonical(path);
    let mut parts = c.split('/').filter(|p| !p.is_empty());
    match parts.next() {
        None => true,
        Some("opt") => matches!(parts.next(), None | Some("nxapps")),
        // The management profile's delivery folder (2026-12-13).  A profile
        // is applied on its signature alone, so WHO puts a signed file there
        // and WHEN is the one thing left to control: never the agent, which
        // could otherwise hold back or re-deliver an operator's signed
        // profile (a reboot command at a moment of its choosing).
        Some("var") => matches!(parts.next(), None | Some("nxmdm" | "nxsmart")),
        Some("sandbox") => parts.last().is_none_or(|last| {
            let lower = last.to_ascii_lowercase();
            // `app.profile` (2026-12-25) says when the device starts the app
            // again and whether its state goes to storage.
            lower.ends_with(".py") || lower.ends_with(".mpy") || lower == "app.profile"
        }),
        _ => false,
    }
}

/// A destination inside `/sandbox`.  A whole FOLDER renamed to such a place
/// brings its `main.py` with it without any write to a path
/// [`app_program_target`] matches, so a folder rename by the agent is
/// refused there (`fs_acl::agent_dir_move_refused`).
#[must_use]
pub fn inside_sandbox(path: &str) -> bool {
    let c = canonical(path);
    let mut parts = c.split('/').filter(|p| !p.is_empty());
    parts.next() == Some("sandbox") && parts.next().is_some()
}

/// Gate for resolved/normalized paths (console verbs).
pub fn console_write_allowed(entries: &[AclEntry], path: &str) -> bool {
    operator_write_allowed(entries, path)
}

/// Write gate for client-supplied, possibly unnormalized paths (SFTP).
pub fn operator_write_allowed(entries: &[AclEntry], path: &str) -> bool {
    path_segments_clean(path)
        && !kernel_only_write_target(path)
        && effective_access(entries, path) == Access::Rw
        && !copy_of_closed(entries, path)
}

/// Read gate for operator read paths (cat, editor open, md view, script
/// run, SFTP open-read/opendir).  Only an explicit `deny` blocks a read.
/// `/export/<name>` is the copy `rec export` makes of `/rec/<name>`: a rule
/// that closes the recording closes the copy too (2026-12-25).
pub fn operator_read_allowed(entries: &[AclEntry], path: &str) -> bool {
    path_segments_clean(path)
        && !kernel_only_path(path)
        && effective_access(entries, path) != Access::Deny
        && !copy_of_closed(entries, path)
}

fn copy_of_closed(entries: &[AclEntry], path: &str) -> bool {
    canonical(path)
        .strip_prefix("/export/")
        .is_some_and(|name| {
            effective_access(entries, &alloc::format!("/rec/{name}")) == Access::Deny
        })
}

/// Parse one `<access> <prefix>` line.  Returns None for blank/comment/
/// malformed lines — a corrupt line must never take the store down; the
/// loader reports the count of skipped lines instead.  Prefixes are
/// absolute paths; folder prefixes conventionally end in '/' but a bare
/// `/var` works too — the match rule keeps it off `/varx`.
pub fn parse_acl_line(line: &str) -> Option<AclEntry> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let (access_tok, prefix) = line.split_once(' ')?;
    let access = access_parse(access_tok)?;
    let prefix = prefix.trim();
    if !prefix.starts_with('/') || !path_segments_clean(prefix) {
        return None;
    }
    Some(AclEntry {
        access,
        prefix: collapsed(prefix),
    })
}

/// Serialize the operator entries (defaults are NOT persisted).
pub fn serialize_acl(entries: &[AclEntry]) -> String {
    let mut out =
        String::from("# NexusAI operator FS ACL — `acl set|remove`; longest prefix wins\n");
    for e in entries {
        out.push_str(e.access.label());
        out.push(' ');
        out.push_str(&e.prefix);
        out.push('\n');
    }
    out
}

/// The default entries as owned structs, for store initialisation.
pub fn default_entries() -> Vec<AclEntry> {
    DEFAULT_ACL
        .iter()
        .filter_map(|(a, p)| {
            Some(AclEntry {
                access: access_parse(a)?,
                prefix: String::from(*p),
            })
        })
        .collect()
}
