//! Pure build-script logic shared by build.rs and the host test crates.
//!
//! 2026-09-29 (CI gap plan Task 2; APPX:testing-ci-release-v06,
//! testing-ci-release-03): build.rs bakes security/layout-relevant constants
//! into every image (OTA trusted-key pass-through, disk-blob LBAs, build id)
//! and had zero tests; and the raw demo clip the kernel include_bytes!-es
//! (`assets/video_raw.bin`, gitignored by `*.bin`) existed only on developer
//! machines, so no clean clone could compile ANY feature set (CI run
//! 31730423392).  std-only, side-effect free, #[path]-mounted by the tests.

/// Geometry of the embedded raw demo clip; must match src/kernel/video.rs
/// `FRAME_WIDTH` / `FRAME_HEIGHT` / `FRAME_COUNT`.
pub const RAW_VIDEO_WIDTH: usize = 320;
pub const RAW_VIDEO_HEIGHT: usize = 240;
pub const RAW_VIDEO_FRAMES: usize = 10;

/// Byte-exact port of the historical `generate_raw_video.py`: red = x
/// gradient, green = y gradient, blue = 100, and a 40-px yellow square that
/// moves 30 px per frame.  `raw_demo_video_matches_historical_asset` pins the
/// sha256 of the asset the shipped images embedded.
pub fn raw_demo_video() -> Vec<u8> {
    let (w, h, sq) = (RAW_VIDEO_WIDTH, RAW_VIDEO_HEIGHT, 40usize);
    let mut out = Vec::with_capacity(w * h * 3 * RAW_VIDEO_FRAMES);
    for i in 0..RAW_VIDEO_FRAMES {
        let sq_x = (i * 30) % (w - sq);
        let sq_y = (h - sq) / 2;
        for y in 0..h {
            for x in 0..w {
                // Python int() truncation == Rust `as u8` for these ranges.
                let mut px = [
                    ((x as f64 / w as f64) * 255.0) as u8,
                    ((y as f64 / h as f64) * 255.0) as u8,
                    100u8,
                ];
                if x >= sq_x && x < sq_x + sq && y >= sq_y && y < sq_y + sq {
                    px = [255, 255, 0];
                }
                out.extend_from_slice(&px);
            }
        }
    }
    out
}

/// `NEXUSAI_LLM_DISK_BLOB_LBA` / `NEXUSAI_TTS_DISK_BLOB_LBA` rule: trim, accept
/// iff it parses as u64, otherwise the default (unchanged semantics).
pub fn lba_trimmed_u64_or(raw: Option<&str>, default: &str) -> String {
    raw.map(|s| s.trim().to_string())
        .filter(|s| s.parse::<u64>().is_ok())
        .unwrap_or_else(|| default.to_string())
}

/// `NEXUSAI_LLM_PLANNER_BLOB_LBA` rule: no trim; accept iff non-empty and all
/// ASCII digits (unchanged semantics — "007" passes, " 7" does not).
pub fn lba_digits_or(raw: Option<&str>, default: &str) -> String {
    raw.filter(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()))
        .map_or_else(|| default.to_string(), std::string::ToString::to_string)
}

/// Outcome of the `NEXUSAI_OTA_TRUSTED_PUBKEY` pass-through check.
#[derive(Debug, PartialEq, Eq)]
pub enum PubkeyHex<'a> {
    Accepted(&'a str),
    Rejected { trimmed_len: usize },
}

/// Trim; exactly 64 ASCII hex digits is emitted as rustc-env, anything else
/// is dropped with a cargo warning so `option_env!` stays None and the
/// fail-closed all-zero key holds (dev/test key path only — production keys
/// come from the eFuse/OTP ceremony, ROT workstream).
pub fn validate_ota_pubkey_hex(raw: &str) -> PubkeyHex<'_> {
    let t = raw.trim();
    if t.len() == 64 && t.bytes().all(|b| b.is_ascii_hexdigit()) {
        PubkeyHex::Accepted(t)
    } else {
        PubkeyHex::Rejected {
            trimmed_len: t.len(),
        }
    }
}

/// Image build id: `<short>` / `<short>-dirty`; "unknown" outside a checkout.
pub fn build_id(short_hash: Option<&str>, dirty: bool) -> String {
    match short_hash.map(str::trim).filter(|s| !s.is_empty()) {
        None => "unknown".to_string(),
        Some(h) if dirty => format!("{h}-dirty"),
        Some(h) => h.to_string(),
    }
}

/// NXCB tenant/group provisioning is exactly 16 bytes encoded as 32 ASCII hex.
pub fn cert_id_is_32_ascii_hex(value: &str) -> bool {
    value.len() == 32 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

pub fn cert_key_len_matches(bytes: &[u8], expected: usize) -> bool {
    bytes.len() == expected
}

/// `NEXUSAI_CERT_SYNC_HOST` (Plan D Task 2, 2026-11-26): the same rules as
/// `https_client::validate_host` (RFC 1035 label bytes, no leading/trailing
/// dot or hyphen, no `..`, 1..=253 bytes), so a host the build accepts is a
/// host the TLS layer will dial.  An IPv4 literal passes (QEMU reaches the
/// e2e certsvc at the slirp gateway `10.0.2.2`).
pub fn cert_sync_host_valid(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 253
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_'))
        && !host.starts_with(['.', '-'])
        && !host.ends_with(['.', '-'])
        && !host.contains("..")
}

/// `NEXUSAI_CERT_SYNC_PORT`: decimal 1..=65535; unset means 443.
pub fn cert_sync_port(value: &str) -> Option<u16> {
    if value.is_empty() {
        return Some(443);
    }
    if !value.bytes().all(|b| b.is_ascii_digit()) || value.len() > 5 {
        return None;
    }
    value.parse::<u16>().ok().filter(|port| *port != 0)
}

/// `NEXUSAI_CERT_SYNC_PIN_SHA256`: SHA-256 of the service's leaf
/// certificate DER (the `server_pin::ServerPinKind::LeafCertSha256` format,
/// the only kind `verify_handshake_pin` checks), 64 hex characters.  The
/// all-zero / all-ones hashes are refused like `ServerPinRegistry::install`
/// refuses them.
pub fn cert_sync_pin(value: &str) -> Option<[u8; 32]> {
    let bytes = value.as_bytes();
    if bytes.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (index, byte) in out.iter_mut().enumerate() {
        let pair = core::str::from_utf8(bytes.get(index * 2..index * 2 + 2)?).ok()?;
        if !pair.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        *byte = u8::from_str_radix(pair, 16).ok()?;
    }
    if out == [0u8; 32] || out == [0xFFu8; 32] {
        return None;
    }
    Some(out)
}

/// `NEXUSAI_CERT_BOARD_SERIAL` (Plan D Task 3, 2026-11-26): the board's
/// stable serial as enrolled in the certificate service — the key under
/// which a trust bundle carries this board's renewed identity certificate.
/// Exactly the enrolment / NXCB0001 rule (certsvc `enroll_board`,
/// `nxcert_bundle::format::valid_board_serial`): 1..=32 bytes of printable
/// ASCII 0x20..=0x7E, so a serial the build accepts can be found in a bundle.
pub fn cert_board_serial_valid(serial: &str) -> bool {
    !serial.is_empty() && serial.len() <= 32 && serial.bytes().all(|b| (0x20..=0x7e).contains(&b))
}
