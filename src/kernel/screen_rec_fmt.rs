//! `NXSR0001` screen-recording container (2026-11-30, `rec screen`).  Pure
//! leaf, host tested in `tests/capture_tests.rs`.
//!
//! Layout (little-endian): 20-byte header `NXSR0001`, u32 width, u32
//! height, u16 nominal fps, u16 flags (`FLAG_*`; was reserved = 0
//! before 2026-12-10, so old files read as flags 0); then records of u32 `t_ms`
//! (since start), u32 `png_len`, png bytes.  Records are appended whole, so a
//! recording cut short by power loss or a full volume is still readable up
//! to its last complete frame — the reader stops quietly at a truncated
//! tail instead of failing the whole file.  `tools/nxsr_to_mp4.py` turns
//! it into an MP4 on the host (no video encoder on the device).

use alloc::string::String;
use alloc::vec::Vec;

pub const MAGIC: [u8; 8] = *b"NXSR0001";
pub const HEADER_LEN: usize = 20;

/// The frames are the COMPOSITED screen: GUI, overlays and AI marks are
/// drawn over any camera or endoscope picture shown on it.  A recording
/// with this flag is never a source recording (source-image integrity,
/// 2026-12-10: the source pixels are only ever overlaid, never changed,
/// and a copy that carries overlays must say so).
pub const FLAG_COMPOSITE: u16 = 1;

/// The frames are SOURCE frames: the camera / endoscope picture exactly as
/// captured (packed RGB888 -> lossless PNG), nothing drawn on it.  Each
/// frame PNG carries `SOURCE_SHA_KEY` = sha256 (hex) of the raw RGB888
/// pixels and `SOURCE_SEQ_KEY` = the camera's frame counter, so a reader
/// can prove a decoded frame is the captured one.  Overlays (detector
/// boxes) go to a separate `.overlay` text track keyed by time and
/// detector frame seq - never into these frames (source-image integrity
/// slice 2, 2026-12-10).
pub const FLAG_SOURCE: u16 = 2;
pub const SOURCE_TEXT: &str =
    "NexusAI source recording: camera frames exactly as captured, no overlays";
pub const SOURCE_SHA_KEY: &str = "SourceSHA256";
pub const SOURCE_SEQ_KEY: &str = "SourceSeq";
pub const SOURCE_BACKEND_KEY: &str = "SourceBackend";
/// Hash chain over the recording (2026-12-10): `SourceChain` of frame k =
/// sha256(chain of frame k-1 || seq u64 LE || `t_ms` u32 LE || frame sha256),
/// starting from `chain_start()`.  A dropped, reordered or swapped frame
/// breaks every later link; the `.chain` sidecar written at stop holds the
/// frame count and the last link, so a cut-off tail shows too.  Not a
/// signature: it shows change; the `.sig` sidecar (below) says who signed it.
pub const SOURCE_CHAIN_KEY: &str = "SourceChain";
const CHAIN_DOMAIN: &[u8] = b"NXSR-SOURCE-CHAIN-1";

/// Link 0 of the chain (`sha` = the sha256 the caller uses).
#[must_use]
pub fn chain_start(sha: fn(&[u8]) -> [u8; 32]) -> [u8; 32] {
    sha(CHAIN_DOMAIN)
}

/// Next link of the chain.
#[must_use]
pub fn chain_next(
    sha: fn(&[u8]) -> [u8; 32],
    prev: &[u8; 32],
    seq: u64,
    t_ms: u32,
    frame_sha: &[u8; 32],
) -> [u8; 32] {
    let mut m = [0u8; 32 + 8 + 4 + 32];
    m[..32].copy_from_slice(prev);
    m[32..40].copy_from_slice(&seq.to_le_bytes());
    m[40..44].copy_from_slice(&t_ms.to_le_bytes());
    m[44..].copy_from_slice(frame_sha);
    sha(&m)
}

/// The `.chain` sidecar text written when a source recording stops.
#[must_use]
pub fn chain_sidecar(frames: u32, head: &[u8; 32]) -> String {
    let mut s = String::from("NXSR-SOURCE-CHAIN-1\nframes ");
    s.push_str(&alloc::format!("{frames}"));
    s.push_str("\nhead ");
    s.push_str(&hex32(head));
    s.push('\n');
    s
}

/// Domain of the `.sig` sidecar (2026-12-10): the device signs
/// `SIG_DOMAIN || <.chain sidecar bytes>` with its recording key, a hybrid
/// Ed25519 + ML-DSA-65 pair derived from the device root key.  Both halves
/// must verify.  Under an EPHEMERAL root key (the default build) the key is
/// new at every boot: the signature then proves only "made by whoever held
/// this boot's key", so a reader must pin the key id from the audit row the
/// device wrote (`rec source key`), never trust the key in the file alone.
pub const SIG_DOMAIN: &[u8] = b"NXSR-SOURCE-SIG-1\n";

/// The bytes the recording key signs for a given `.chain` sidecar text.
#[must_use]
pub fn sig_message(chain_text: &[u8]) -> Vec<u8> {
    let mut m = Vec::with_capacity(SIG_DOMAIN.len() + chain_text.len());
    m.extend_from_slice(SIG_DOMAIN);
    m.extend_from_slice(chain_text);
    m
}

/// Lower-case hex of any byte string.
#[must_use]
pub fn hex(d: &[u8]) -> String {
    const H: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(d.len() * 2);
    for b in d {
        s.push(H[(b >> 4) as usize] as char);
        s.push(H[(b & 15) as usize] as char);
    }
    s
}

/// Key id = first 16 bytes of sha256(ed25519 pk || ml-dsa-65 pk), hex.
#[must_use]
pub fn key_id(sha: fn(&[u8]) -> [u8; 32], ed_pk: &[u8], pq_pk: &[u8]) -> String {
    let mut m = Vec::with_capacity(ed_pk.len() + pq_pk.len());
    m.extend_from_slice(ed_pk);
    m.extend_from_slice(pq_pk);
    hex(&sha(&m)[..16])
}

/// The `.sig` sidecar text.  `root` is `provisioned` or `ephemeral`.
#[must_use]
pub fn sig_sidecar(root: &str, kid: &str, ed_pk: &[u8], pq_pk: &[u8], sig: &[u8]) -> String {
    let mut s = String::from("NXSR-SOURCE-SIG-1\nroot ");
    s.push_str(root);
    s.push_str("\nkeyid ");
    s.push_str(kid);
    s.push_str("\ned25519 ");
    s.push_str(&hex(ed_pk));
    s.push_str("\nmldsa65 ");
    s.push_str(&hex(pq_pk));
    s.push_str("\nsig ");
    s.push_str(&hex(sig));
    s.push('\n');
    s
}

/// One line of the `.overlay` track: `t_ms det_seq n` then, per box,
/// ` x,y,w,h,class,score_x1000`, in SOURCE-frame pixels.
#[must_use]
pub fn overlay_line(t_ms: u32, det_seq: u64, boxes: &[(u16, u16, u16, u16, u16, u16)]) -> String {
    use core::fmt::Write;
    let mut s = String::new();
    let _ = write!(s, "{t_ms} {det_seq} {}", boxes.len());
    for b in boxes {
        let _ = write!(s, " {},{},{},{},{},{}", b.0, b.1, b.2, b.3, b.4, b.5);
    }
    s.push('\n');
    s
}

/// Lower-case hex of a sha256.
#[must_use]
pub fn hex32(d: &[u8; 32]) -> String {
    const H: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(64);
    for b in d {
        s.push(H[(b >> 4) as usize] as char);
        s.push(H[(b & 15) as usize] as char);
    }
    s
}

/// PNG `tEXt` key and value every screen capture carries, for the same
/// reason as `FLAG_COMPOSITE`.
pub const COMPOSITE_TEXT_KEY: &str = "Description";
pub const COMPOSITE_TEXT: &str =
    "NexusAI screen composite: GUI and overlays are drawn over any source image; this is not a source image";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    pub width: u32,
    pub height: u32,
    pub fps: u16,
    pub flags: u16,
}

impl Header {
    #[must_use]
    pub fn composite(&self) -> bool {
        self.flags & FLAG_COMPOSITE != 0
    }
    #[must_use]
    pub fn source(&self) -> bool {
        self.flags & FLAG_SOURCE != 0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecError {
    BadHeader,
}

#[must_use]
pub fn header(width: u32, height: u32, fps: u16, flags: u16) -> [u8; HEADER_LEN] {
    let mut h = [0u8; HEADER_LEN];
    h[..8].copy_from_slice(&MAGIC);
    h[8..12].copy_from_slice(&width.to_le_bytes());
    h[12..16].copy_from_slice(&height.to_le_bytes());
    h[16..18].copy_from_slice(&fps.to_le_bytes());
    h[18..20].copy_from_slice(&flags.to_le_bytes());
    h
}

#[must_use]
pub fn record_prefix(t_ms: u32, png_len: u32) -> [u8; 8] {
    let mut p = [0u8; 8];
    p[..4].copy_from_slice(&t_ms.to_le_bytes());
    p[4..].copy_from_slice(&png_len.to_le_bytes());
    p
}

fn le32(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

pub struct Reader<'a> {
    rest: &'a [u8],
}

impl<'a> Reader<'a> {
    /// # Errors
    /// `BadHeader` when the magic or header length is wrong.
    pub fn new(bytes: &'a [u8]) -> Result<(Header, Reader<'a>), RecError> {
        if bytes.len() < HEADER_LEN || bytes[..8] != MAGIC {
            return Err(RecError::BadHeader);
        }
        let hdr = Header {
            width: le32(&bytes[8..]),
            height: le32(&bytes[12..]),
            fps: u16::from_le_bytes([bytes[16], bytes[17]]),
            flags: u16::from_le_bytes([bytes[18], bytes[19]]),
        };
        Ok((
            hdr,
            Reader {
                rest: &bytes[HEADER_LEN..],
            },
        ))
    }
}

impl<'a> Iterator for Reader<'a> {
    type Item = (u32, &'a [u8]);

    fn next(&mut self) -> Option<Self::Item> {
        if self.rest.len() < 8 {
            return None;
        }
        let t = le32(self.rest);
        let n = le32(&self.rest[4..]) as usize;
        let body = self.rest.get(8..8usize.checked_add(n)?)?;
        self.rest = &self.rest[8 + n..];
        Some((t, body))
    }
}

/// Black out the part of RGB888 row `y` that lies inside `rect`
/// (x, y, w, h), clipped to the row.  Used to keep a secret that is drawn
/// on the screen (the TOTP enrolment QR, `user_cli`) out of every capture.
pub fn mask_row(row: &mut [u8], y: usize, rect: (usize, usize, usize, usize)) {
    let (rx, ry, rw, rh) = rect;
    if y < ry || y >= ry.saturating_add(rh) {
        return;
    }
    let px = row.len() / 3;
    let a = rx.min(px);
    let b = rx.saturating_add(rw).min(px);
    row[a * 3..b * 3].fill(0);
}
