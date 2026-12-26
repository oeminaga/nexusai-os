//! A signed Python app under its own identity (2026-12-24, UCF SBX-001).
//!
//! `/opt/nxapps/<name>.py.nsmf` signs the code of `/sandbox/<name>/` (the
//! text of `app_code`) and says which rights the app has.  With no manifest
//! an app runs as it always did, with the common script rights.  With one it
//! runs with exactly the manifest's rights or not at all: a file that was
//! changed, added or cannot be read, a bad signature or an older version is a
//! refusal, never a run with fewer checks.  Spec section 4 of
//! `docs/superpowers/specs/2026-12-24-app-medical-access-design.md`.
//!
//! This file reads and decides; `python::execute_app` runs.  While an app
//! runs, [`Running`] is what the rest of the kernel asks about it, and
//! [`import_allowed`] decides for every file the interpreter reads as code.

use alloc::string::String;
use alloc::vec::Vec;

use super::app_code::{self, BadCode, Code, CodeFile};
pub use super::app_ids::{audit_user, claim_id, release_id, Running};
use super::audit::{audit_log, AuditAction, AuditResult};
use super::crypto::sha256;
use super::fs;
use super::sandbox::capability::{self, ScriptId};
use super::sandbox::manifest::{self, ManifestError};

/// Where manifests lie, next to the Wasm apps and theirs.
const STORE: &str = "/opt/nxapps";
const EXT: &str = ".py.nsmf";
/// More than the hybrid manifest needs (3425 bytes).
const MANIFEST_MAX: u64 = 4096;

const UNREADABLE: &str = "a file or folder of the app cannot be read";
const CHANGED: &str =
    "the app's code does not match its manifest (changed, added or signed for another app)";
pub const ID_RANGE: &str = "manifest script id outside the app range 32..63";
const OLDER: &str = "manifest version not newer than the installed one";

const _: () = assert!(audit_user(0) > super::user_store_codec::MAX_USER_ID);

pub enum Launch {
    /// No manifest: the common identity, as before.
    Plain,
    /// The app, its signed files and the bytes of `main.py` that were hashed.
    Own(Running, Code, String),
}

struct Grant {
    app: Running,
    /// An equal version is refused at a second install, so the same file is
    /// known by its hash and not installed again.
    manifest_sha: [u8; 32],
}

static GRANTS: spin::Mutex<Vec<Grant>> = spin::Mutex::new(Vec::new());
static RUNNING: spin::Mutex<Option<(Running, Code)>> = spin::Mutex::new(None);

pub fn manifest_error(e: ManifestError) -> &'static str {
    match e {
        ManifestError::Malformed => "manifest malformed",
        ManifestError::TrustAnchorMissing => "no sandbox trust anchor provisioned",
        ManifestError::InvalidSignature => "manifest signature invalid",
        ManifestError::ReplayedVersion => OLDER,
        ManifestError::InvalidScriptId => "manifest script id invalid",
        ManifestError::RegistryFull => "capability registry full",
    }
}

/// May `owner` install a grant under `id`?  An id that has rights but no
/// owner here (the ops bundle, the console script) is somebody else's too:
/// `manifest::install` would revoke them.
pub fn may_install(id: ScriptId, owner: &str) -> Result<(), &'static str> {
    super::app_ids::may_claim(id, owner)?;
    if !super::app_ids::owns(id, owner) && capability::is_registered(id) {
        return Err(super::app_ids::NOT_AN_APP);
    }
    Ok(())
}

/// Take `id` after the install; `before` = the id this owner had until now.
pub fn installed_under(
    id: ScriptId,
    owner: &str,
    before: Option<ScriptId>,
) -> Result<(), &'static str> {
    claim_id(id, owner)?;
    if let Some(old) = before.filter(|old| *old != id) {
        // First its rights, then the id: a free id that still has rights is
        // refused to everybody (2026-12-24).
        capability::revoke_script(old);
        release_id(old, owner);
    }
    Ok(())
}

/// The whole file; `None` when it does not exist.  Any other trouble is an
/// error, never "no manifest".
fn read_file(path: &str, max: u64) -> Result<Option<Vec<u8>>, &'static str> {
    let size = match fs::stat_path(path) {
        Ok((fs::NodeType::File, size)) => size,
        Err(fs::FsError::NotFound) => return Ok(None),
        Ok(_) | Err(_) => return Err(UNREADABLE),
    };
    if size > max {
        return Err("a file of the app is too large");
    }
    let size = usize::try_from(size).map_err(|_| UNREADABLE)?;
    // A zero-length buffer is refused by nobody, but one byte more also
    // shows a file that grew since `stat`.
    let mut buf = alloc::vec![0u8; size + 1];
    match fs::read_file_path(path, &mut buf) {
        Ok(got) if got == size => {
            buf.truncate(got);
            Ok(Some(buf))
        }
        _ => Err(UNREADABLE),
    }
}

/// Every entry of a folder: `list_dir` stops silently at the end of its
/// buffer, and a file left out would be a file nobody signed.
fn list_folder(path: &str) -> Result<Vec<fs::DirListEntry>, &'static str> {
    let Ok(Some(dir)) = fs::resolve_path(path) else {
        return Err(UNREADABLE);
    };
    let mut len = 64;
    loop {
        let mut entries = alloc::vec![fs::DirListEntry::empty(); len];
        let count = fs::list_dir(dir, &mut entries).map_err(|_| UNREADABLE)?;
        if count < len {
            entries.truncate(count);
            return Ok(entries);
        }
        len *= 2;
    }
}

fn entry_name(e: &fs::DirListEntry) -> Result<&str, &'static str> {
    e.name
        .get(..usize::from(e.name_len))
        .and_then(|n| core::str::from_utf8(n).ok())
        .ok_or(UNREADABLE)
}

fn bad_code(e: BadCode) -> &'static str {
    match e {
        BadCode::NoMain => "no main.py in the app folder",
        BadCode::TooMany => "more than 64 code files",
        BadCode::TooLarge => "more than 2 MiB of code",
        BadCode::BadPath => "a code file has a name that cannot be signed",
    }
}

/// All code of the app as it lies in the file system now, and `main.py`.
/// Hidden entries too, and every folder: what an import could reach.
fn read_code(name: &str) -> Result<(Code, String), &'static str> {
    let root = root_of(name);
    let mut found: Vec<(String, u64)> = Vec::new();
    let mut folders = alloc::vec![String::new()];
    while let Some(prefix) = folders.pop() {
        let path = alloc::format!("{root}/{prefix}");
        if !crate::kernel::fs_acl::read_allowed(path.trim_end_matches('/')) {
            return Err(UNREADABLE);
        }
        for e in list_folder(path.trim_end_matches('/'))? {
            let rel = alloc::format!("{prefix}{}", entry_name(&e)?);
            if e.node_type == fs::NodeType::Directory {
                folders.push(rel + "/");
            } else if app_code::is_signed(&rel) {
                found.push((rel, e.size));
            }
        }
        if found.len() > app_code::MAX_FILES {
            return Err(bad_code(BadCode::TooMany));
        }
    }
    // Before anything is read: the sizes bound the memory and the time.
    let total = found.iter().fold(0u64, |n, (_, s)| n.saturating_add(*s));
    if total > app_code::MAX_BYTES {
        return Err(bad_code(BadCode::TooLarge));
    }
    let mut main = None;
    let mut files = Vec::with_capacity(found.len());
    for (path, size) in found {
        let full = alloc::format!("{root}/{path}");
        if !crate::kernel::fs_acl::read_allowed(&full) {
            return Err(UNREADABLE);
        }
        let bytes = read_file(&full, size)?.ok_or(UNREADABLE)?;
        files.push(CodeFile {
            size: u32::try_from(bytes.len()).map_err(|_| UNREADABLE)?,
            sha256: sha256(&bytes),
            path,
        });
        if files.last().is_some_and(|f| f.path == "main.py") {
            main = Some(bytes);
        }
    }
    let code = Code::new(name, files).map_err(bad_code)?;
    let main = main.ok_or(bad_code(BadCode::NoMain))?;
    let main = String::from_utf8(main).map_err(|_| "main.py is not UTF-8 text")?;
    Ok((code, main))
}

/// SHA-256 of the signed form of the app's code as it lies in the file system,
/// signed or not (management report, 2026-12-25).
pub fn code_digest(name: &str) -> Option<[u8; 32]> {
    code_now(name).map(|(_, digest)| digest)
}

/// The same with the list of files it was made from.
pub fn code_now(name: &str) -> Option<(Code, [u8; 32])> {
    let (code, _) = read_code(name).ok()?;
    let digest = sha256(code.text().as_bytes());
    Some((code, digest))
}

/// SHA-256 of one whole file of at most `max` bytes.
pub fn file_digest(path: &str, max: u64) -> Option<[u8; 32]> {
    read_file(path, max).ok().flatten().map(|b| sha256(&b))
}

/// Is there a manifest, good or bad?  Only a clear "not found" is a no.
pub fn has_manifest(name: &str) -> bool {
    !matches!(
        fs::stat_path(&alloc::format!("{STORE}/{name}{EXT}")),
        Err(fs::FsError::NotFound)
    )
}

fn root_of(name: &str) -> String {
    alloc::format!("/sandbox/{name}")
}

type Checked = (Running, Code, String, [u8; 32], Vec<u8>);

/// Everything a run needs to be true, without changing anything.  `None` =
/// the app has no manifest.
fn check(name: &str) -> Result<Option<Checked>, &'static str> {
    if !app_code::valid_name(name) {
        return Err("invalid app name");
    }
    let Some(bytes) = read_file(&alloc::format!("{STORE}/{name}{EXT}"), MANIFEST_MAX)? else {
        return Ok(None);
    };
    let manifest_sha = sha256(&bytes);
    let known = GRANTS
        .lock()
        .iter()
        .find(|g| g.app.name == name && g.manifest_sha == manifest_sha)
        .map(|g| g.app.clone());
    let app = if let Some(app) = known {
        app
    } else {
        let m = manifest::verify(&bytes).map_err(manifest_error)?;
        if !super::app_ids::app_id(m.script_id) {
            return Err(ID_RANGE);
        }
        may_install(m.script_id, &alloc::format!("py:{name}"))?;
        if !manifest::is_newer(m.script_id, m.version) {
            return Err(OLDER);
        }
        Running {
            name: String::from(name),
            script: m.script_id,
            caps: m.caps,
            digest: m.source_hash,
        }
    };
    let (code, main) = read_code(name)?;
    if sha256(code.text().as_bytes()) != app.digest {
        return Err(CHANGED);
    }
    Ok(Some((app, code, main, manifest_sha, bytes)))
}

/// How `app run <name>` runs, with the grant installed.  The code is compared
/// BEFORE the install: a manifest lying under the wrong name must not take
/// the id of the app it was signed for.
fn prepare(name: &str) -> Result<Launch, &'static str> {
    let Some((app, code, main, manifest_sha, bytes)) = check(name)? else {
        return Ok(Launch::Plain);
    };
    let mut grants = GRANTS.lock();
    if !grants
        .iter()
        .any(|g| g.app.name == name && g.manifest_sha == manifest_sha)
    {
        manifest::install(&bytes).map_err(manifest_error)?;
        let before = grants.iter().find(|g| g.app.name == name);
        installed_under(
            app.script,
            &alloc::format!("py:{name}"),
            before.map(|g| g.app.script),
        )?;
        grants.retain(|g| g.app.name != name);
        grants.push(Grant {
            app: app.clone(),
            manifest_sha,
        });
    }
    Ok(Launch::Own(app, code, main))
}

/// [`prepare`] for a run: a refusal is a row in the audit chain.
pub fn resolve(name: &str) -> Result<Launch, &'static str> {
    prepare_or_refuse(name, "app_run_start")
}

/// `row` = what was refused: at boot nobody started an app, and the chain
/// must not say so (2026-12-24).
fn prepare_or_refuse(name: &str, row: &'static str) -> Result<Launch, &'static str> {
    prepare(name).inspect_err(|why| {
        if *why == CHANGED {
            // capability.rs contract: a binding failure is a CapabilityDeny row.
            audit_log(
                0,
                AuditAction::CapabilityDeny,
                "sandbox_source_mismatch",
                AuditResult::Denied,
                super::crypto::crc32(name.as_bytes()),
            );
        }
        audit_log(
            0,
            AuditAction::AppRun,
            row,
            AuditResult::Denied,
            super::crypto::crc32(name.as_bytes()),
        );
    })
}

/// The app as `resolve` would run it now, without installing, claiming or
/// auditing anything (for `medical app`).  `None` = no manifest.
pub fn installed(name: &str) -> Result<Option<Running>, &'static str> {
    Ok(check(name)?.map(|(app, ..)| app))
}

/// Boot, after the ops bundle set the trust anchor: every signed app takes
/// its id and version before anything can run.  One that does not fit is
/// left out and refused, with its reason, at `app run`.
pub fn boot_install_manifests() {
    if !matches!(fs::resolve_path(STORE), Ok(Some(_))) {
        return;
    }
    for e in list_folder(STORE).unwrap_or_default() {
        if let Some(name) = entry_name(&e).ok().and_then(|n| n.strip_suffix(EXT)) {
            let _ = prepare_or_refuse(name, "app_boot_install");
        }
    }
}

/// The app that runs under its own identity right now.
pub fn running() -> Option<Running> {
    RUNNING.lock().as_ref().map(|(app, _)| app.clone())
}

/// The time an app has its identity: from the fresh interpreter to the end of
/// its code, on every way out.
#[must_use = "the identity ends when this drops"]
pub struct Identity(());

/// `None` when an app already runs; it must not start another one.
pub fn begin(app: Running, code: Code) -> Option<Identity> {
    let (script, digest) = (app.script, app.digest);
    // No audit row is written while the lock is held (2026-12-24): whatever a
    // row sets off may ask who is running, and would wait for ever.
    {
        let mut running = RUNNING.lock();
        if running.is_some() {
            return None;
        }
        *running = Some((app, code));
    }
    note_run(script, digest, "app_run_start");
    Some(Identity(()))
}

impl Drop for Identity {
    fn drop(&mut self) {
        // A statement of its own: in the `if let` the lock would last until
        // after the row.
        let ended = RUNNING.lock().take();
        if let Some((app, _)) = ended {
            note_run(app.script, app.digest, "app_run_end");
        }
        capability::clear_current_script();
    }
}

fn note_run(script: u32, digest: [u8; 32], what: &'static str) {
    let [a, b, c, d, ..] = digest;
    audit_log(
        audit_user(script),
        AuditAction::AppRun,
        what,
        AuditResult::Success,
        u32::from_le_bytes([a, b, c, d]),
    );
}

/// The one folder a running app imports from; `None` = the common rules.  An
/// app without a signature has one while a state is kept for it (2026-12-26).
pub fn import_root() -> Option<String> {
    let own = RUNNING.lock().as_ref().map(|(app, _)| root_of(&app.name));
    own.or_else(|| super::app_state::bound_app().map(|name| root_of(&name)))
}

/// May the running app execute `bytes`, just read from `path`?  Asked where
/// the interpreter gets the bytes, so nothing the app does to `sys.path` or
/// to its folder gets around it.  `true` when no app has its own identity.
pub fn import_allowed(path: &str, bytes: &[u8]) -> bool {
    if RUNNING.lock().is_none() {
        return super::app_state::code_allowed(path, bytes);
    }
    let hash = sha256(bytes);
    let asked = RUNNING.lock().as_ref().map(|(app, code)| {
        let ok = path
            .strip_prefix(root_of(&app.name).as_str())
            .and_then(|p| p.strip_prefix('/'))
            .is_some_and(|rel| code.allows(rel, &hash));
        (ok, app.script)
    });
    let Some((ok, script)) = asked else {
        return true;
    };
    if !ok {
        // Counted: an app may try in a loop.
        super::refusal_svc::note(super::refusals::Refusal {
            user: audit_user(script),
            script,
            action: AuditAction::CapabilityDeny,
            what: "app_import_unsigned",
            again: "app_import_unsigned-again",
            hash: super::audit_path::path_hash(path),
        });
        super::audit::flush_if_pressured();
    }
    ok
}
