//! In-memory stand-in for `crate::kernel::fs` (C-AUDITSHIM support file).
//!
//! CI gap plan Task 8, 2026-09-29.  Implements exactly the path-level subset
//! the mounted REAL modules call — audit.rs persistence (create_dir_path,
//! read_file_path, stat_path, resolve_path, delete_path, create_file_path,
//! rename_path, append_file_path), tls.rs pin manifests (read_file_path,
//! FsError::NotFound), and the agentic seed installer + agent registry
//! (upsert_file_path, list_dir/DirListEntry, directory delete; 2026-10-11)
//! — with the signatures of src/kernel/fs.rs, plus fault injection. The cert
//! bundle load tests also use the EFS2-matching path normalizer. EFS2 itself
//! is tested against the real fs.rs in tests/kernel_unit_tests.rs.
//!
//! Tree semantics mirror EFS2 where the callers depend on them: every path
//! has a stable inode id (so `list_dir(resolve_path(dir))` lists THAT
//! directory), `create_dir_path` is mkdir -p and idempotent, a file's
//! ancestors exist as directories, a non-empty directory cannot be deleted,
//! and a path component over 32 bytes is `NameTooLong` (EFS2
//! `MAX_NAME_LEN` — the limit the 2026-10-11 agentic naming fix was for).
use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard};

/// `fs::persist_state` stand-in (2026-11-27, degraded-review I-2/I-4): the
/// state the persistence-OFF gates read; tests set it, `reset` restores
/// Persistent.
static PERSIST: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

pub fn persist_state() -> crate::kernel::persistence_policy::PersistState {
    use crate::kernel::persistence_policy::PersistState;
    match PERSIST.load(std::sync::atomic::Ordering::Acquire) {
        1 => PersistState::Degraded,
        2 => PersistState::RebootRequired,
        3 => PersistState::Volatile,
        _ => PersistState::Persistent,
    }
}

pub fn set_persist_state(state: crate::kernel::persistence_policy::PersistState) {
    PERSIST.store(
        crate::kernel::persistence_policy::code(state),
        std::sync::atomic::Ordering::Release,
    );
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum FsError {
    NotInitialized,
    AlreadyExists,
    NotFound,
    BufferTooSmall,
    Corrupted,
    NoBlockSpace,
    NameTooLong,
    NotDirectory,
    NotEmpty,
    InvalidPath,
}

/// EFS2 limits (src/kernel/fs.rs).
pub const MAX_NAME_LEN: usize = 32;
pub const MAX_PATH_LEN: usize = 192;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum NodeType {
    File,
    Directory,
}

struct State {
    files: BTreeMap<String, Vec<u8>>,
    dirs: BTreeMap<String, ()>,
    /// Interned path -> inode id (index + 1); stable for the test's life.
    inodes: Vec<String>,
    read_error: Option<FsError>,
    append_fails: bool,
    /// Paths written by `upsert_file_path`, oldest first (cert-sync
    /// state-first ordering test, 2026-11-26).
    upserts: Vec<String>,
    /// Fault injection for `upsert_file_path` (cert sync torn-write tests,
    /// 2026-11-26 final review I-1): `(n, err)` lets `n` more upserts
    /// succeed, then fails the next one with `err` WITHOUT writing it (a
    /// full volume, or the power cut that never reached it), then clears.
    upsert_fail_after: Option<(usize, FsError)>,
    /// Every upsert of this path fails, what is there stays (2026-12-24).
    upsert_never: Option<String>,
    /// Full data area (N-1, 2026-11-26): an upsert of MORE than `n` bytes
    /// fails `NoBlockSpace` without writing, every time, while a small
    /// inline record (EFS2 keeps files up to its inline limit in the log
    /// record itself) still lands — the reviewer's torn-pair recipe.
    full_above: Option<usize>,
    /// The files after each commit since `keep_steps`: what a power cut there
    /// leaves (2026-12-24).
    steps: Option<Vec<BTreeMap<String, Vec<u8>>>>,
}

impl State {
    fn committed(&mut self) {
        if let Some(steps) = &mut self.steps {
            steps.push(self.files.clone());
        }
    }
}

static STATE: Mutex<State> = Mutex::new(State {
    files: BTreeMap::new(),
    dirs: BTreeMap::new(),
    inodes: Vec::new(),
    read_error: None,
    append_fails: false,
    upserts: Vec::new(),
    upsert_fail_after: None,
    upsert_never: None,
    full_above: None,
    steps: None,
});
static SERIAL: Mutex<()> = Mutex::new(());

fn state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Hold for the whole test when it depends on FS contents.
pub fn serial() -> MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}
pub fn reset() {
    let mut s = state();
    s.files.clear();
    s.dirs.clear();
    s.inodes.clear();
    s.read_error = None;
    s.append_fails = false;
    s.upserts.clear();
    s.upsert_fail_after = None;
    s.upsert_never = None;
    s.full_above = None;
    s.steps = None;
    PERSIST.store(0, std::sync::atomic::Ordering::Release);
}
/// Let `succeed` more `upsert_file_path` calls through, then fail exactly
/// one with `err` (nothing written), then behave normally again.
pub fn fail_upsert_after(succeed: usize, err: FsError) {
    state().upsert_fail_after = Some((succeed, err));
}
/// No upsert of `path` succeeds (`None` = all do again).
pub fn set_upsert_never(path: Option<&str>) {
    state().upsert_never = path.map(String::from);
}
/// Volume full for writes larger than `bytes` (`None` = space again).
pub fn set_full_above(bytes: Option<usize>) {
    state().full_above = bytes;
}
/// Drain the `upsert_file_path` order log.
pub fn take_upserts() -> Vec<String> {
    core::mem::take(&mut state().upserts)
}
pub fn put(path: &str, data: &[u8]) {
    state().files.insert(path.to_string(), data.to_vec());
}
pub fn get(path: &str) -> Option<Vec<u8>> {
    state().files.get(path).cloned()
}
pub fn set_read_error(err: Option<FsError>) {
    state().read_error = err;
}
pub fn set_append_failure(fail: bool) {
    state().append_fails = fail;
}

/// From now on, keep the files as each commit leaves them.
pub fn keep_steps() {
    state().steps = Some(Vec::new());
}
pub fn take_steps() -> Vec<BTreeMap<String, Vec<u8>>> {
    state().steps.take().unwrap_or_default()
}
/// The volume after a power cut.
pub fn restore(files: BTreeMap<String, Vec<u8>>) {
    state().files = files;
}

fn validate_component(name: &str) -> Result<(), FsError> {
    for &byte in name.as_bytes() {
        if byte < 0x20 || byte == 0x7f || byte == b'\\' {
            return Err(FsError::InvalidPath);
        }
    }
    if name.is_empty() || name.len() > MAX_NAME_LEN {
        return Err(FsError::NameTooLong);
    }
    if name == "." || name == ".." || name.as_bytes().contains(&b'/') {
        return Err(FsError::InvalidPath);
    }
    Ok(())
}

/// Mirror EFS2's public normalizer so host-mounted services see the same
/// canonical path for ACL checks, metadata and reads as the board does.
pub fn normalize_path(path: &str, out: &mut [u8; MAX_PATH_LEN]) -> Result<usize, FsError> {
    if !path.starts_with('/') || path.bytes().any(|b| b < 0x20 || b == 0x7f || b == b'\\') {
        return Err(FsError::InvalidPath);
    }
    let mut len = 1usize;
    out[0] = b'/';
    for component in path.split('/').filter(|part| !part.is_empty()) {
        validate_component(component)?;
        let bytes = component.as_bytes();
        let required = if len == 1 {
            bytes.len()
        } else {
            bytes.len() + 1
        };
        if len + required > out.len() {
            return Err(FsError::InvalidPath);
        }
        if len > 1 {
            out[len] = b'/';
            len += 1;
        }
        out[len..len + bytes.len()].copy_from_slice(bytes);
        len += bytes.len();
    }
    Ok(len)
}

fn normalized(path: &str) -> Result<String, FsError> {
    let mut bytes = [0u8; MAX_PATH_LEN];
    let len = normalize_path(path, &mut bytes)?;
    core::str::from_utf8(&bytes[..len])
        .map(String::from)
        .map_err(|_| FsError::InvalidPath)
}

fn check_name(path: &str) -> Result<(), FsError> {
    if path.split('/').any(|c| c.len() > MAX_NAME_LEN) {
        return Err(FsError::NameTooLong);
    }
    Ok(())
}

fn intern(s: &mut State, path: &str) -> u16 {
    match s.inodes.iter().position(|p| p == path) {
        Some(i) => (i + 1) as u16,
        None => {
            s.inodes.push(path.to_string());
            s.inodes.len() as u16
        }
    }
}

/// A directory exists if it was created or if anything lives beneath it
/// (EFS2 cannot hold a file whose parent directory is missing).
fn is_dir(s: &State, path: &str) -> bool {
    if path == "/" || s.dirs.contains_key(path) {
        return true;
    }
    let prefix = format!("{path}/");
    s.files
        .keys()
        .chain(s.dirs.keys())
        .any(|k| k.starts_with(&prefix))
}

pub fn resolve_path(path: &str) -> Result<Option<u16>, FsError> {
    let mut s = state();
    Ok(if s.files.contains_key(path) || is_dir(&s, path) {
        Some(intern(&mut s, path))
    } else {
        None
    })
}
pub fn stat_path(path: &str) -> Result<(NodeType, u64), FsError> {
    let path = normalized(path)?;
    let s = state();
    if let Some(d) = s.files.get(&path) {
        return Ok((NodeType::File, d.len() as u64));
    }
    if is_dir(&s, &path) {
        return Ok((NodeType::Directory, 0));
    }
    Err(FsError::NotFound)
}
/// mkdir -p, idempotent on an existing directory (like EFS2's
/// `op_create_dir_path`).
pub fn create_dir_path(path: &str) -> Result<u16, FsError> {
    check_name(path)?;
    let mut s = state();
    if s.files.contains_key(path) {
        return Err(FsError::NotDirectory);
    }
    let mut cur = String::new();
    for comp in path.split('/').filter(|c| !c.is_empty()) {
        cur.push('/');
        cur.push_str(comp);
        s.dirs.insert(cur.clone(), ());
    }
    Ok(intern(&mut s, path))
}
pub fn create_file_path(path: &str, data: &[u8]) -> Result<u16, FsError> {
    check_name(path)?;
    let mut s = state();
    if s.files.contains_key(path) {
        return Err(FsError::AlreadyExists);
    }
    s.files.insert(path.to_string(), data.to_vec());
    s.committed();
    Ok(intern(&mut s, path))
}
/// Mirrors src/kernel/fs.rs's create-or-overwrite semantics (used by
/// `agentic_seed::install_all` to lay the compiled-in seed over
/// `/etc/agentic` without first checking whether the file already exists).
pub fn upsert_file_path(path: &str, data: &[u8]) -> Result<u16, FsError> {
    check_name(path)?;
    let mut s = state();
    match s.upsert_fail_after {
        Some((0, err)) => {
            s.upsert_fail_after = None;
            return Err(err);
        }
        Some((n, err)) => s.upsert_fail_after = Some((n - 1, err)),
        None => {}
    }
    if s.dirs.contains_key(path) {
        return Err(FsError::NotDirectory);
    }
    if s.upsert_never.as_deref() == Some(path) {
        return Err(FsError::NoBlockSpace);
    }
    if s.full_above.is_some_and(|n| data.len() > n) {
        return Err(FsError::NoBlockSpace);
    }
    s.files.insert(path.to_string(), data.to_vec());
    s.upserts.push(path.to_string());
    s.committed();
    Ok(intern(&mut s, path))
}

/// Mirrors src/kernel/fs.rs `DirListEntry` (the fields callers read).
#[derive(Copy, Clone)]
pub struct DirListEntry {
    pub inode_id: u16,
    pub node_type: NodeType,
    pub name_len: u8,
    pub name: [u8; MAX_NAME_LEN],
    pub size: u64,
}

impl DirListEntry {
    pub const fn empty() -> Self {
        Self {
            inode_id: 0,
            node_type: NodeType::File,
            name_len: 0,
            name: [0; MAX_NAME_LEN],
            size: 0,
        }
    }
}

/// Lists the direct children of the directory with inode `parent_inode`
/// (sorted by name), stopping at the end of `out` exactly like EFS2.
pub fn list_dir(parent_inode: u16, out: &mut [DirListEntry]) -> Result<usize, FsError> {
    let mut s = state();
    let dir = s
        .inodes
        .get(usize::from(parent_inode).wrapping_sub(1))
        .cloned()
        .ok_or(FsError::NotFound)?;
    if s.files.contains_key(&dir) {
        return Err(FsError::NotDirectory);
    }
    if !is_dir(&s, &dir) {
        return Err(FsError::NotFound);
    }
    let prefix = if dir == "/" {
        String::from("/")
    } else {
        format!("{dir}/")
    };
    let mut children: BTreeMap<String, (NodeType, u64)> = BTreeMap::new();
    for (k, v) in &s.files {
        if let Some(rest) = k.strip_prefix(&prefix) {
            match rest.split_once('/') {
                None => {
                    children.insert(rest.to_string(), (NodeType::File, v.len() as u64));
                }
                Some((d, _)) => {
                    children
                        .entry(d.to_string())
                        .or_insert((NodeType::Directory, 0));
                }
            }
        }
    }
    for k in s.dirs.keys() {
        if let Some(rest) = k.strip_prefix(&prefix) {
            let d = rest.split('/').next().unwrap_or(rest);
            if !d.is_empty() {
                children
                    .entry(d.to_string())
                    .or_insert((NodeType::Directory, 0));
            }
        }
    }
    let mut n = 0;
    for (name, (node_type, size)) in children {
        if n >= out.len() {
            break;
        }
        let child_path = format!("{prefix}{name}");
        let mut entry = DirListEntry::empty();
        entry.inode_id = intern(&mut s, &child_path);
        entry.node_type = node_type;
        let len = name.len().min(MAX_NAME_LEN);
        entry.name[..len].copy_from_slice(&name.as_bytes()[..len]);
        entry.name_len = len as u8;
        entry.size = size;
        out[n] = entry;
        n += 1;
    }
    Ok(n)
}
pub fn append_file_path(path: &str, data: &[u8]) -> Result<(), FsError> {
    let mut s = state();
    if s.append_fails {
        return Err(FsError::NoBlockSpace);
    }
    match s.files.get_mut(path) {
        Some(f) => {
            f.extend_from_slice(data);
            s.committed();
            Ok(())
        }
        None => Err(FsError::NotFound),
    }
}
pub fn read_file_path(path: &str, out: &mut [u8]) -> Result<usize, FsError> {
    let path = normalized(path)?;
    let s = state();
    if let Some(e) = s.read_error {
        return Err(e);
    }
    let d = s.files.get(&path).ok_or(FsError::NotFound)?;
    if d.len() > out.len() {
        return Err(FsError::BufferTooSmall);
    }
    out[..d.len()].copy_from_slice(d);
    Ok(d.len())
}
/// Chunked read (offset + bounded out), mirroring fs.rs:3263 — needed by
/// audit.rs `verify_persisted`.
pub fn read_file_chunk_path(path: &str, offset: usize, out: &mut [u8]) -> Result<usize, FsError> {
    let s = state();
    if let Some(e) = s.read_error {
        return Err(e);
    }
    let d = s.files.get(path).ok_or(FsError::NotFound)?;
    if offset >= d.len() {
        return Ok(0);
    }
    let n = (d.len() - offset).min(out.len());
    out[..n].copy_from_slice(&d[offset..offset + n]);
    Ok(n)
}
pub fn rename_path(old: &str, new: &str) -> Result<(), FsError> {
    let mut s = state();
    if s.files.contains_key(new) || is_dir(&s, new) {
        return Err(FsError::AlreadyExists);
    }
    if is_dir(&s, old) {
        let moved = |k: &String| match k.strip_prefix(old) {
            Some(rest) if rest.is_empty() || rest.starts_with('/') => format!("{new}{rest}"),
            _ => k.clone(),
        };
        s.files = s.files.iter().map(|(k, v)| (moved(k), v.clone())).collect();
        s.dirs = s.dirs.keys().map(|k| (moved(k), ())).collect();
        s.committed();
        return Ok(());
    }
    let d = s.files.remove(old).ok_or(FsError::NotFound)?;
    s.files.insert(new.to_string(), d);
    s.committed();
    Ok(())
}
/// Deletes a file, or an EMPTY directory (EFS2 refuses a non-empty one).
pub fn delete_path(path: &str) -> Result<(), FsError> {
    let mut s = state();
    if s.files.remove(path).is_some() {
        s.committed();
        return Ok(());
    }
    if !is_dir(&s, path) {
        return Err(FsError::NotFound);
    }
    let prefix = format!("{path}/");
    if s.files
        .keys()
        .chain(s.dirs.keys())
        .any(|k| k.starts_with(&prefix))
    {
        return Err(FsError::NotEmpty);
    }
    s.dirs.remove(path);
    Ok(())
}
