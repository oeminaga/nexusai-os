//! Text-skill library — named text snippets stored under
//! `/etc/agentic/skills/<name>.txt` (the top-level `skill` command, the
//! Python `skill_*` bindings, and genesis prompt injection).
//!
//! Executable skills used to live beside them as `<name>.dag.json`; since
//! 2026-10-11 they are `SKILL.md` packages in per-skill DIRECTORIES of the
//! same `/etc/agentic/skills` tree, owned by `agent_registry` (spec
//! docs/superpowers/specs/2026-10-11-agent-router-skills-design.md §4.3).
//! `skill_list` keeps to `.txt` regular files, so the two kinds never
//! bleed into each other's listing.

extern crate alloc;
use alloc::string::String;

pub const SKILLS_DIR: &str = "/etc/agentic/skills";
pub const SKILL_NAME_MAX: usize = 64;
pub const SKILL_CONTENT_MAX: usize = 4096;

fn validate_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= SKILL_NAME_MAX
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// True when a directory entry is a live skill file rather than a
/// zero-byte tombstone.  Both `*_remove` functions unlink properly now,
/// but earlier builds "removed" a skill by writing an empty file over it
/// (and `*_remove` on a name that never existed even CREATED one), so a
/// filesystem provisioned before that fix still carries tombstones.
/// Listing them would offer the operator — and the planner prompt — names
/// that `show`/`run` then report as not-found.  An inode that cannot be
/// stat'ed is treated as a tombstone for the same reason.
fn entry_has_content(entry: &crate::kernel::fs::DirListEntry) -> bool {
    matches!(
        crate::kernel::fs::stat_inode(entry.inode_id),
        Ok((crate::kernel::fs::NodeType::File, size)) if size > 0
    )
}

/// Unlink `path`, mapping a missing file to `"not-found"` so removing a
/// skill that was never saved reports the truth instead of silently
/// succeeding.
fn remove_skill_file(path: &str) -> Result<(), &'static str> {
    match crate::kernel::fs::delete_path(path) {
        Ok(()) => Ok(()),
        Err(crate::kernel::fs::FsError::NotFound) => Err("not-found"),
        Err(_) => Err("fs-error"),
    }
}

fn skill_path(name: &str) -> String {
    let mut p = String::from(SKILLS_DIR);
    p.push('/');
    p.push_str(name);
    p.push_str(".txt");
    p
}

pub fn skill_add(name: &str, content: &str) -> Result<(), &'static str> {
    if !validate_name(name) {
        return Err("invalid-name");
    }
    if content.len() > SKILL_CONTENT_MAX {
        return Err("content-too-large");
    }
    let _ = crate::kernel::fs::create_dir_path(SKILLS_DIR);
    let path = skill_path(name);
    crate::kernel::fs::upsert_file_path(&path, content.as_bytes()).map_err(|_| "fs-error")?;
    Ok(())
}

pub fn skill_get(name: &str, out: &mut [u8]) -> Result<usize, &'static str> {
    if !validate_name(name) {
        return Err("invalid-name");
    }
    let path = skill_path(name);
    let n = crate::kernel::fs::read_file_path(&path, out).map_err(|_| "not-found")?;
    if n == 0 {
        return Err("not-found");
    }
    Ok(n)
}

pub fn skill_remove(name: &str) -> Result<(), &'static str> {
    if !validate_name(name) {
        return Err("invalid-name");
    }
    remove_skill_file(&skill_path(name))
}

pub fn skill_list(out: &mut [u8]) -> Result<usize, &'static str> {
    let inode = crate::kernel::fs::resolve_path(SKILLS_DIR)
        .map_err(|_| "fs-error")?
        .ok_or("not-found")?;
    let mut entries = [crate::kernel::fs::DirListEntry::empty(); 64];
    let n = crate::kernel::fs::list_dir(inode, &mut entries).map_err(|_| "fs-error")?;
    let mut pos = 0usize;
    for entry in &entries[..n] {
        let name_len = entry.name_len as usize;
        let raw = &entry.name[..name_len];
        // Only ".txt" entries belong to the text-skill listing — the
        // directory also holds the executable-skill package directories
        // (`agent_registry`), which must never appear here.
        let Some(name) = raw.strip_suffix(b".txt") else {
            continue;
        };
        if name.is_empty() || !entry_has_content(entry) {
            continue;
        }
        if pos + name.len() + 1 > out.len() {
            break;
        }
        if pos > 0 {
            out[pos] = b'\n';
            pos += 1;
        }
        out[pos..pos + name.len()].copy_from_slice(name);
        pos += name.len();
    }
    Ok(pos)
}

// 2026-10-29 (IEC 62304 §5.5.2): `Result` retained deliberately: mirrors the
// sibling injector signatures and leaves room for out-buffer capacity errors
// without an API break.
#[allow(clippy::unnecessary_wraps)]
pub fn skill_inject(names: &str, out: &mut [u8]) -> Result<usize, &'static str> {
    let mut pos = 0usize;
    let sep = b"\n---\n";
    let mut first = true;
    for name in names.split(',') {
        let name = name.trim();
        if name.is_empty() {
            continue;
        }
        let mut buf = [0u8; SKILL_CONTENT_MAX];
        let Ok(n) = skill_get(name, &mut buf) else {
            continue;
        };
        if !first {
            if pos + sep.len() > out.len() {
                break;
            }
            out[pos..pos + sep.len()].copy_from_slice(sep);
            pos += sep.len();
        }
        first = false;
        let to_copy = n.min(out.len() - pos);
        out[pos..pos + to_copy].copy_from_slice(&buf[..to_copy]);
        pos += to_copy;
    }
    Ok(pos)
}
