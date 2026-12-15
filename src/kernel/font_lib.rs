//! Font library registry (2026-11-28): the families the GUI can draw with.
//!
//! A family is one or two `NXFP0001` packs (`font_pack.rs`): regular and,
//! optionally, bold.  Packs come from two places:
//!
//! * **Embedded** in the kernel image (`fonts-embedded`, `build.rs` →
//!   `embedded_fonts.rs`).  This is how the default family reaches the
//!   boards: the RK3588 images stage no file tree and run a per-boot random
//!   FS key by default, so a file in `/system/fonts` does not reliably
//!   survive a reboot there.
//! * **Files** `/system/fonts/<family>-<regular|bold>.nxf`, staged by the
//!   QEMU image build or added on a running device with `font install`.  A
//!   file pack overrides an embedded pack of the same family and weight.
//!
//! File packs are read into RAM on first use (ordinary heap — never the
//! `MODEL_HEAP`, never the low DMA heap), at most `MAX_FILE_PACKS` files and
//! `MAX_RESIDENT_BYTES` resident; loading past the budget drops the other
//! loaded file packs first.  A pack that fails validation is marked bad and
//! the text falls back to the builtin Edge Neo font — a font can never take
//! the display down.
//!
//! `FaceId`s are stable for the life of the boot (family slots are reused,
//! never renumbered), so a cached id never points at a different family.
//! Spec: docs/superpowers/specs/2026-11-28-font-library-design.md

use alloc::string::String;
use alloc::vec::Vec;
use spin::Mutex;

use super::font_pack::{self, Strike};

include!(concat!(env!("OUT_DIR"), "/embedded_fonts.rs"));

pub const FONT_DIR: &str = "/system/fonts";
/// The name that always means the builtin Edge Neo font.
pub const BUILTIN_NAME: &str = "builtin";
pub const MAX_FILE_PACKS: usize = 8;
pub const MAX_RESIDENT_BYTES: usize = 8 * 1024 * 1024;
/// Family slots.  More than the file cap because embedded families and
/// removed-then-forgotten names keep their slot (stable `FaceId`s).
const MAX_FAMILIES: usize = 16;

/// A typeface the text entry points can draw with.  `BUILTIN` is Edge Neo;
/// anything else names a family slot of this registry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FaceId(u8);

impl FaceId {
    pub const BUILTIN: FaceId = FaceId(0);

    pub fn is_builtin(self) -> bool {
        self.0 == 0
    }
}

struct FilePack {
    size: usize,
    /// Loaded and fully validated bytes.
    bytes: Option<Vec<u8>>,
    /// Failed to read or validate once; not retried until the next rescan.
    bad: bool,
}

#[derive(Default)]
struct Weight {
    embedded: Option<&'static [u8]>,
    file: Option<FilePack>,
}

impl Weight {
    fn available(&self) -> bool {
        self.embedded.is_some() || self.file.as_ref().is_some_and(|f| !f.bad)
    }
}

struct Family {
    name: String,
    /// `[regular, bold]`.
    weights: [Weight; 2],
}

impl Family {
    fn available(&self) -> bool {
        self.weights.iter().any(Weight::available)
    }
}

struct State {
    families: Vec<Family>,
    ui: FaceId,
    resident: usize,
}

static STATE: Mutex<State> = Mutex::new(State {
    families: Vec::new(),
    ui: FaceId::BUILTIN,
    resident: 0,
});

/// One family as the console and Python see it.
#[allow(clippy::struct_excessive_bools)] // four independent facts, read by name
pub struct FamilyInfo {
    pub name: String,
    pub regular: bool,
    pub bold: bool,
    /// At least one weight is drawn from a file in `/system/fonts`.
    pub file: bool,
    /// At least one weight is built into the kernel image.
    pub embedded: bool,
    /// Line-box heights of the regular (else bold) pack, when it is loaded
    /// or embedded; empty for a file pack not read yet.
    pub sizes: Vec<u8>,
}

fn pack_path(family: &str, bold: bool) -> String {
    let mut p = String::from(FONT_DIR);
    p.push('/');
    p.push_str(family);
    p.push('-');
    p.push_str(font_pack::weight_name(bold));
    p.push_str(font_pack::PACK_EXT);
    p
}

impl State {
    fn family_index(&self, name: &str) -> Option<usize> {
        self.families.iter().position(|f| f.name == name)
    }

    fn family_slot(&mut self, name: &str) -> Option<usize> {
        if let Some(i) = self.family_index(name) {
            return Some(i);
        }
        if self.families.len() >= MAX_FAMILIES {
            return None;
        }
        self.families.push(Family {
            name: String::from(name),
            weights: [Weight::default(), Weight::default()],
        });
        Some(self.families.len() - 1)
    }

    fn face_of(&self, name: &str) -> FaceId {
        match self.family_index(name) {
            Some(i) if self.families[i].available() => FaceId(u8::try_from(i + 1).unwrap_or(0)),
            _ => FaceId::BUILTIN,
        }
    }

    fn drop_loaded(&mut self, keep: Option<(usize, usize)>) {
        for (fi, fam) in self.families.iter_mut().enumerate() {
            for (wi, w) in fam.weights.iter_mut().enumerate() {
                if keep == Some((fi, wi)) {
                    continue;
                }
                if let Some(file) = w.file.as_mut() {
                    if let Some(b) = file.bytes.take() {
                        self.resident = self.resident.saturating_sub(b.len());
                    }
                }
            }
        }
    }

    /// Make the file pack at (`fi`, `wi`) resident; false marks it bad.
    fn load_file(&mut self, fi: usize, wi: usize) -> bool {
        let (size, path, name) = {
            let fam = &self.families[fi];
            let Some(file) = fam.weights[wi].file.as_ref() else {
                return false;
            };
            if file.bytes.is_some() {
                return true;
            }
            if file.bad {
                return false;
            }
            (file.size, pack_path(&fam.name, wi == 1), fam.name.clone())
        };
        let ok = (font_pack::HEADER_LEN..=font_pack::MAX_PACK_BYTES).contains(&size);
        let mut loaded = None;
        if ok {
            // Past the budget: the other loaded file packs go first.  They
            // reload on their next use; embedded packs cost no heap.
            if self.resident + size > MAX_RESIDENT_BYTES {
                self.drop_loaded(None);
            }
            let mut buf = alloc::vec![0u8; size];
            if let Ok(n) = crate::kernel::fs::read_file_path(&path, &mut buf) {
                buf.truncate(n);
                // Full validation (CRC + every table) on every load: the
                // file may have been replaced since it was installed.
                // The content must be the family and weight the file name
                // claims, or `font=inter` could draw some other pack.
                if font_pack::parse(&buf).is_ok_and(|p| p.family() == name && p.bold() == (wi == 1))
                {
                    loaded = Some(buf);
                }
            }
        }
        let Some(file) = self.families[fi].weights[wi].file.as_mut() else {
            return false;
        };
        if let Some(buf) = loaded {
            self.resident += buf.len();
            file.bytes = Some(buf);
            true
        } else {
            file.bad = true;
            false
        }
    }

    /// The bytes to draw (`fi`, `wi`) with: the file pack when it loads,
    /// else the embedded one.
    fn bytes_for(&mut self, fi: usize, wi: usize) -> Option<&[u8]> {
        if self.families[fi].weights[wi].file.is_some() && self.load_file(fi, wi) {
            return self.families[fi].weights[wi]
                .file
                .as_ref()
                .and_then(|f| f.bytes.as_deref());
        }
        self.families[fi].weights[wi].embedded
    }
}

/// Register the embedded packs and scan `/system/fonts`.  Called once at
/// boot after the filesystem is up; safe to call again.
pub fn init() {
    {
        let mut st = STATE.lock();
        for (_stem, bytes) in EMBEDDED {
            // Validated once here; a pack that does not parse (a stale
            // build artefact) is simply not offered.
            let Ok(pack) = font_pack::parse(bytes) else {
                continue;
            };
            let wi = usize::from(pack.bold());
            if let Some(fi) = st.family_slot(pack.family()) {
                st.families[fi].weights[wi].embedded = Some(bytes);
            }
        }
    }
    rescan();
}

/// Re-read the list of pack files.  Loaded file packs are dropped (they
/// reload on next use) so a replaced or removed file never keeps drawing.
pub fn rescan() {
    use crate::kernel::fs;
    let mut found: Vec<(String, bool, usize)> = Vec::new();
    if let Ok(Some(dir)) = fs::resolve_path(FONT_DIR) {
        let mut entries = alloc::vec![fs::DirListEntry::empty(); 128];
        if let Ok(n) = fs::list_dir(dir, &mut entries) {
            for e in entries.iter().take(n) {
                if e.node_type != fs::NodeType::File {
                    continue;
                }
                let Ok(name) = core::str::from_utf8(&e.name[..usize::from(e.name_len)]) else {
                    continue;
                };
                let Some(stem) = name.strip_suffix(font_pack::PACK_EXT) else {
                    continue;
                };
                let Some((family, bold)) = font_pack::split_stem(stem) else {
                    continue;
                };
                let size = usize::try_from(e.size).unwrap_or(usize::MAX);
                found.push((String::from(family), bold, size));
            }
        }
    }
    // Name order, so which files count toward the cap does not depend on
    // directory order.
    found.sort();
    found.truncate(MAX_FILE_PACKS);

    let mut st = STATE.lock();
    st.drop_loaded(None);
    for fam in &mut st.families {
        for w in &mut fam.weights {
            w.file = None;
        }
    }
    for (family, bold, size) in found {
        if let Some(fi) = st.family_slot(&family) {
            st.families[fi].weights[usize::from(bold)].file = Some(FilePack {
                size,
                bytes: None,
                bad: false,
            });
        }
    }
    // A default whose family just vanished falls back to builtin.
    let ui = st.ui;
    if !ui.is_builtin()
        && !st
            .families
            .get(usize::from(ui.0) - 1)
            .is_some_and(Family::available)
    {
        st.ui = FaceId::BUILTIN;
    }
}

/// Number of pack files currently in `/system/fonts` (toward the cap of 8).
pub fn file_pack_count() -> usize {
    let st = STATE.lock();
    st.families
        .iter()
        .flat_map(|f| f.weights.iter())
        .filter(|w| w.file.is_some())
        .count()
}

/// The face for `family`, or `BUILTIN` when the name is `builtin`, unknown
/// or currently has no usable pack.
pub fn face(family: &str) -> FaceId {
    if family == BUILTIN_NAME {
        return FaceId::BUILTIN;
    }
    STATE.lock().face_of(family)
}

pub fn has_family(family: &str) -> bool {
    !face(family).is_builtin()
}

/// Whether `family` has a pack built into the kernel image.
pub fn has_embedded(family: &str) -> bool {
    let st = STATE.lock();
    st.family_index(family)
        .is_some_and(|i| st.families[i].weights.iter().any(|w| w.embedded.is_some()))
}

/// The licence text of a family built into the kernel image (the OFL must
/// travel with the font; the board images have no file tree to carry it).
pub fn embedded_license(family: &str) -> Option<&'static str> {
    EMBEDDED_LICENSES
        .iter()
        .find(|(name, _)| *name == family)
        .map(|(_, text)| *text)
}

pub fn family_of(face: FaceId) -> String {
    if face.is_builtin() {
        return String::from(BUILTIN_NAME);
    }
    let st = STATE.lock();
    st.families
        .get(usize::from(face.0) - 1)
        .map_or_else(|| String::from(BUILTIN_NAME), |f| f.name.clone())
}

/// The face GUI text uses when a window names none (`display.font`).
pub fn ui_face() -> FaceId {
    STATE.lock().ui
}

/// Select the UI font for this boot.  `builtin` always succeeds; an unknown
/// family is refused and the current choice kept.
pub fn set_ui_family(name: &str) -> bool {
    let mut st = STATE.lock();
    if name == BUILTIN_NAME {
        st.ui = FaceId::BUILTIN;
        return true;
    }
    let face = st.face_of(name);
    if face.is_builtin() {
        return false;
    }
    st.ui = face;
    true
}

pub fn list() -> Vec<FamilyInfo> {
    let mut st = STATE.lock();
    let mut out = Vec::new();
    for fi in 0..st.families.len() {
        if !st.families[fi].available() {
            continue;
        }
        let pick = usize::from(!st.families[fi].weights[0].available());
        let sizes = st
            .bytes_for(fi, pick)
            .and_then(font_pack::open_validated)
            .map(|p| p.strike_heights().collect())
            .unwrap_or_default();
        // `bytes_for` may have marked a damaged file bad: re-read the flags.
        let fam = &st.families[fi];
        if !fam.available() {
            continue;
        }
        out.push(FamilyInfo {
            name: fam.name.clone(),
            regular: fam.weights[0].available(),
            bold: fam.weights[1].available(),
            file: fam
                .weights
                .iter()
                .any(|w| w.file.as_ref().is_some_and(|f| !f.bad)),
            embedded: fam.weights.iter().any(|w| w.embedded.is_some()),
            sizes,
        });
    }
    out
}

/// Run `f` with the strike to draw a `box_h`-px row of `face` text with.
///
/// `f` gets `None` — draw with the builtin font — when the face is builtin,
/// the family has no usable pack, no strike is small enough, or the registry
/// is busy (re-entrancy is refused rather than deadlocked).  The `bool` is
/// false when bold was asked for but only the regular pack exists, so the
/// caller emboldens by smearing, as the builtin font does.
///
/// `f` runs under the registry lock: it must not call back into this module.
pub fn with_strike<R>(
    face: FaceId,
    bold: bool,
    box_h: usize,
    f: impl FnOnce(Option<(&Strike<'_>, bool)>) -> R,
) -> R {
    if face.is_builtin() {
        return f(None);
    }
    let Some(mut st) = STATE.try_lock() else {
        return f(None);
    };
    let fi = usize::from(face.0) - 1;
    if fi >= st.families.len() {
        return f(None);
    }
    let order: [(usize, bool); 2] = if bold {
        [(1, true), (0, false)]
    } else {
        [(0, true), (1, true)]
    };
    for (wi, real) in order {
        if !st.families[fi].weights[wi].available() {
            continue;
        }
        let Some(bytes) = st.bytes_for(fi, wi) else {
            continue;
        };
        let Some(pack) = font_pack::open_validated(bytes) else {
            continue;
        };
        return match pack.strike_for(box_h) {
            Some(strike) => f(Some((&strike, real))),
            None => f(None),
        };
    }
    f(None)
}

// ---------------------------------------------------------------------------
// Ambient face
// ---------------------------------------------------------------------------
//
// NXUI draws most text itself but hands buttons and check labels to the
// shared painters in `wm.rs`, which the Python `gui` toolkit ALSO uses — and
// the toolkit must stay on the builtin font (its layout is 8-px cell
// arithmetic).  So the face is not an argument threaded through every
// painter: the NXUI engine and the window-manager compositor set an AMBIENT
// face for the span of their own drawing (`ambient_scope`, restored on
// drop), and `font::draw_ambient` / `ambient_width` read it.  Outside such a
// span the ambient face is `BUILTIN`, so every other caller of those
// painters draws exactly as before.
//
// Single GUI thread (the kernel-wide invariant `font.rs` already relies
// on); the atomics are for `static` safety, not cross-core use.

static AMBIENT_FACE: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);
static AMBIENT_BOLD: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Restores the previous ambient face when dropped.
pub struct AmbientScope {
    prev_face: u8,
    prev_bold: bool,
}

impl Drop for AmbientScope {
    fn drop(&mut self) {
        use core::sync::atomic::Ordering::Relaxed;
        AMBIENT_FACE.store(self.prev_face, Relaxed);
        AMBIENT_BOLD.store(self.prev_bold, Relaxed);
    }
}

/// Make `face` (and `bold`) the ambient face until the returned scope drops.
#[must_use = "the ambient face is restored when the scope is dropped"]
pub fn ambient_scope(face: FaceId, bold: bool) -> AmbientScope {
    use core::sync::atomic::Ordering::Relaxed;
    AmbientScope {
        prev_face: AMBIENT_FACE.swap(face.0, Relaxed),
        prev_bold: AMBIENT_BOLD.swap(bold, Relaxed),
    }
}

/// The face and weight ambient text is drawn with right now.
pub fn ambient() -> (FaceId, bool) {
    use core::sync::atomic::Ordering::Relaxed;
    (
        FaceId(AMBIENT_FACE.load(Relaxed)),
        AMBIENT_BOLD.load(Relaxed),
    )
}

/// Why `install` refused a pack.
pub enum InstallError {
    /// Not a valid pack; the stable `FPnn` code.
    Refused(&'static str),
    /// `MAX_FILE_PACKS` files are already installed.
    Full,
    /// The filesystem refused the write (not mounted, full, read-only).
    Write,
}

/// Validate `data` and store it as `/system/fonts/<family>-<weight>.nxf`
/// (replacing a pack of the same family and weight).  This is the
/// kernel-internal writer behind `font install`: `/system` is read-only in
/// the operator ACL, and the only bytes that can land here are ones the
/// bounded parser accepted.  Returns the family and whether it is bold.
pub fn install(data: &[u8]) -> Result<(String, bool), InstallError> {
    use crate::kernel::fs;
    let pack = font_pack::parse(data).map_err(|e| InstallError::Refused(e.code()))?;
    let (family, bold) = (String::from(pack.family()), pack.bold());
    let path = pack_path(&family, bold);
    let replacing = matches!(fs::stat_path(&path), Ok((fs::NodeType::File, _)));
    if !replacing && file_pack_count() >= MAX_FILE_PACKS {
        return Err(InstallError::Full);
    }
    if !matches!(fs::resolve_path("/system"), Ok(Some(_))) {
        let _ = fs::create_dir_path("/system");
    }
    if !matches!(fs::resolve_path(FONT_DIR), Ok(Some(_))) {
        let _ = fs::create_dir_path(FONT_DIR);
    }
    fs::upsert_file_path(&path, data).map_err(|_| InstallError::Write)?;
    rescan();
    Ok((family, bold))
}

/// Delete the pack files of `family`.  Returns how many were removed;
/// embedded packs are part of the kernel image and stay.
pub fn remove_files(family: &str) -> usize {
    use crate::kernel::fs;
    // The name becomes part of a path this kernel-internal writer deletes,
    // past the operator ACL: only a well-formed family name may get here
    // (`font remove ../../var/x` must not reach `/var/x-regular.nxf`).
    if !font_pack::valid_family(family.as_bytes()) {
        return 0;
    }
    let mut removed = 0;
    for bold in [false, true] {
        let path = pack_path(family, bold);
        if matches!(fs::stat_path(&path), Ok((fs::NodeType::File, _)))
            && fs::delete_path(&path).is_ok()
        {
            removed += 1;
        }
    }
    if removed > 0 {
        rescan();
    }
    removed
}
