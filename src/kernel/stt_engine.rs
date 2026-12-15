//! Speech-to-text glue (2026-12-01, feature `stt`): loads a `.nxstt`
//! Whisper pack from a raw disk blob and turns a WAV file's bytes into text
//! for the console verb `listen`. The model arithmetic lives in the pure
//! leaves (`wav`, `stt_mel`, `stt_infer`, `stt_tokenizer`); this file only
//! owns the resident pack and the disk read.
//!
//! On-disk blob (written by `tools/append_pack_to_image.py --magic
//! NXSTTPK1BLOB`, the TTS convention): one 512-byte header sector —
//! [0..12) magic, [16..24) pack bytes u64 LE — then the pack. With no baked
//! default LBA the operator names it (`listen load <lba>`), so a boot never
//! reads an arbitrary card region as a model. Board image recipes may bake
//! `NEXUSAI_STT_DISK_BLOB_LBA`; the first STT call then lazy-loads that exact
//! image-declared blob instead of requiring a separate operator command.
//!
//! Console core only (single caller); a `BUSY` flag refuses re-entry
//! rather than serialising, since one transcription holds ~46 MiB of
//! activations.

use alloc::string::String;
use alloc::vec::Vec;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::kernel::stt_infer::{SttError, SttModel, SttWorkspace};
use crate::kernel::stt_mel;
use crate::kernel::stt_pack_header;
use crate::kernel::stt_tokenizer::SttVocab;
use crate::kernel::wav;

#[cfg(feature = "board-local-llm")]
use crate::drivers::blk_dwmmc as diskblk;
#[cfg(not(feature = "board-local-llm"))]
use crate::drivers::blk_virtio as diskblk;

const BLOB_HEADER_MAGIC: &[u8; 12] = b"NXSTTPK1BLOB";
/// whisper-tiny.en f16 is 72.5 MiB, base.en 139 MiB (the medical pack,
/// 2026-12-13; the 128 MiB cap refused it); refuse torn headers well before
/// a runaway allocation.  small.en (~470 MiB) stays out on purpose: its
/// time per turn on the A76 cores is unmeasured.
const BLOB_MAX_PACK_BYTES: usize = 256 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListenError {
    NoModel,
    Busy,
    Disk,
    BadBlob,
    BadPack,
    NoMemory,
    Wav(wav::WavError),
    Cancelled,
    /// File missing, not a file, unreadable, or refused by the FS ACL.
    Read,
}

impl ListenError {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NoModel => "no speech model loaded (listen load <lba>)",
            Self::Busy => "busy (another transcription is running)",
            Self::Disk => "disk read failed",
            Self::BadBlob => "no speech pack at that LBA (bad blob header)",
            Self::BadPack => "speech pack is invalid",
            Self::NoMemory => "not enough memory",
            Self::Wav(wav::WavError::UnsupportedFormat) => {
                "unsupported WAV format (16-bit PCM only)"
            }
            Self::Wav(_) => "not a WAV file",
            Self::Cancelled => "cancelled",
            Self::Read => "cannot read file",
        }
    }
}

pub struct ListenReport {
    pub tokens: u32,
    pub truncated: bool,
}

/// Resident speech model.  `pack` may be longer than `len` (whole sectors);
/// `ws` is the large transcription workspace, made on the first `listen` and
/// reused (and wiped) every turn instead of leaking a fresh low-heap arena.
struct Loaded {
    pack: Vec<u8>,
    len: usize,
    lba: u64,
    ws: Option<SttWorkspace>,
}

struct Slot(UnsafeCell<Option<Loaded>>);
// SAFETY: written only by `load_from_lba` and read only by `listen_bytes`,
// both console-core callers serialised by `BUSY`.
unsafe impl Sync for Slot {}
static PACK: Slot = Slot(UnsafeCell::new(None));
static BUSY: AtomicBool = AtomicBool::new(false);

struct BusyGuard;
impl BusyGuard {
    fn take() -> Result<Self, ListenError> {
        BUSY.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map(|_| Self)
            .map_err(|_| ListenError::Busy)
    }
}
impl Drop for BusyGuard {
    fn drop(&mut self) {
        BUSY.store(false, Ordering::Release);
    }
}

/// LBA of the resident pack, if one is loaded.
#[must_use]
pub fn loaded_lba() -> Option<u64> {
    // SAFETY: see `Slot`.
    unsafe { (*PACK.0.get()).as_ref().map(|l| l.lba) }
}

/// Load the image-declared Whisper blob on first use. An empty build-time
/// LBA preserves the manual-only behavior used by generic/QEMU images.
pub fn ensure_loaded_with_progress(
    on_progress: &mut dyn FnMut(u64, u64),
) -> Result<(), ListenError> {
    if loaded_lba().is_some() {
        return Ok(());
    }
    let Ok(lba) = env!("NEXUSAI_STT_DISK_BLOB_LBA").parse::<u64>() else {
        return Err(ListenError::NoModel);
    };
    if lba == 0 {
        return Err(ListenError::NoModel);
    }
    let result = load_from_lba(lba, on_progress);
    crate::kernel::audit::audit_log(
        0,
        crate::kernel::audit::AuditAction::ConfigChange,
        "stt_autoload",
        if result.is_ok() {
            crate::kernel::audit::AuditResult::Success
        } else {
            crate::kernel::audit::AuditResult::Failure
        },
        lba as u32,
    );
    result
}

pub fn ensure_loaded() -> Result<(), ListenError> {
    ensure_loaded_with_progress(&mut |_, _| {})
}

/// Read and validate the blob at `lba`, replacing any resident pack.
/// `on_progress(done, total)` is called per MiB read.
pub fn load_from_lba(lba: u64, on_progress: &mut dyn FnMut(u64, u64)) -> Result<(), ListenError> {
    const CHUNK: usize = 1024 * 1024;
    let _busy = BusyGuard::take()?;
    let cap = diskblk::capacity_sectors().ok_or(ListenError::Disk)?;
    if lba >= cap {
        return Err(ListenError::Disk);
    }
    let hl = usize::try_from(lba).map_err(|_| ListenError::Disk)?;
    let mut header = [0u8; diskblk::SECTOR_SIZE];
    diskblk::read_block(hl, &mut header).map_err(|()| ListenError::Disk)?;
    if &header[..12] != BLOB_HEADER_MAGIC {
        return Err(ListenError::BadBlob);
    }
    let mut n8 = [0u8; 8];
    n8.copy_from_slice(&header[16..24]);
    let n = usize::try_from(u64::from_le_bytes(n8)).map_err(|_| ListenError::BadBlob)?;
    if n == 0 || n > BLOB_MAX_PACK_BYTES {
        return Err(ListenError::BadBlob);
    }
    let sectors = n.div_ceil(diskblk::SECTOR_SIZE);
    if lba + 1 + sectors as u64 > cap {
        return Err(ListenError::Disk);
    }
    // Drop the old pack first so a reload does not need both resident.
    // SAFETY: see `Slot`; BUSY is held.
    unsafe { *PACK.0.get() = None };
    let mut pack = big_u8(sectors * diskblk::SECTOR_SIZE).ok_or(ListenError::NoMemory)?;
    let mut done = 0usize;
    while done < pack.len() {
        let len = (pack.len() - done).min(CHUNK);
        diskblk::read_blocks(
            hl + 1 + done / diskblk::SECTOR_SIZE,
            &mut pack[done..done + len],
        )
        .map_err(|()| ListenError::Disk)?;
        done += len;
        crate::kernel::fault::pet_tick();
        on_progress(done.min(n) as u64, n as u64);
    }
    // Full bind (names + shapes) now, not at the first `listen`.
    SttModel::load(&pack[..n]).map_err(|_| ListenError::BadPack)?;
    let h = stt_pack_header::parse_header(&pack[..n]).map_err(|_| ListenError::BadPack)?;
    SttVocab::from_pack(&pack[..n], &h).map_err(|_| ListenError::BadPack)?;
    // SAFETY: see `Slot`; BUSY is held.
    unsafe {
        *PACK.0.get() = Some(Loaded {
            pack,
            len: n,
            lba,
            ws: None,
        });
    }
    Ok(())
}

/// Memory for the speech model's large buffers (2026-12-02): the high
/// MODEL_HEAP when the board has one (RK3588 images with
/// `npu-high-dram-model-heap`), else the global heap (QEMU, host).  Below
/// the DualHeap's 128 MiB routing threshold a plain Vec lands in the low
/// bump heap, which never frees and which the NPU DMA staging needs.
fn big_u8(len: usize) -> Option<Vec<u8>> {
    if crate::kernel::allocator::MODEL_HEAP.is_initialized() {
        return crate::kernel::highdram::alloc_zeroed_u8_from(
            &crate::kernel::allocator::MODEL_HEAP,
            len,
        );
    }
    let mut v = Vec::new();
    v.try_reserve_exact(len).ok()?;
    v.resize(len, 0);
    Some(v)
}

fn big_f32(len: usize) -> Option<Vec<f32>> {
    if crate::kernel::allocator::MODEL_HEAP.is_initialized() {
        return crate::kernel::highdram::alloc_zeroed_f32_from(
            &crate::kernel::allocator::MODEL_HEAP,
            len,
        );
    }
    let mut v = Vec::new();
    v.try_reserve_exact(len).ok()?;
    v.resize(len, 0.0);
    Some(v)
}

/// Transcribe a whole WAV file's bytes (first 30 s) into `out`.
pub fn listen_bytes(
    wav_bytes: &[u8],
    out: &mut String,
    cancel: &mut dyn FnMut() -> bool,
) -> Result<ListenReport, ListenError> {
    let info = wav::parse(wav_bytes).map_err(ListenError::Wav)?;
    transcribe(wav_bytes, &info, out, cancel)
}

/// Transcribe audio held in memory — live capture, no file (2026-12-02).
/// `pcm` is either a whole WAV (starts with `RIFF`) or raw interleaved
/// 16-bit LE PCM at `rate` Hz with `channels` channels.  Same limits as a
/// file: 8-192 kHz, 1-8 channels, first 30 s.
pub fn listen_pcm(
    pcm: &[u8],
    rate: u32,
    channels: u16,
    out: &mut String,
    cancel: &mut dyn FnMut() -> bool,
) -> Result<ListenReport, ListenError> {
    if pcm.starts_with(b"RIFF") {
        return listen_bytes(pcm, out, cancel);
    }
    let info = wav::raw_info(pcm.len(), rate, channels).map_err(ListenError::Wav)?;
    transcribe(pcm, &info, out, cancel)
}

fn transcribe(
    bytes: &[u8],
    info: &wav::WavInfo,
    out: &mut String,
    cancel: &mut dyn FnMut() -> bool,
) -> Result<ListenReport, ListenError> {
    ensure_loaded()?;
    let _busy = BusyGuard::take()?;
    // SAFETY: see `Slot`; BUSY is held, so no load replaces the pack.
    let loaded = unsafe { (*PACK.0.get()).as_mut() }.ok_or(ListenError::NoModel)?;
    let pack: &[u8] = &loaded.pack[..loaded.len];
    let model = SttModel::load(pack).map_err(|_| ListenError::BadPack)?;
    if loaded.ws.is_none() {
        loaded.ws =
            Some(SttWorkspace::try_new_with(&model, &mut big_f32).ok_or(ListenError::NoMemory)?);
    }
    let Some(ws) = loaded.ws.as_mut() else {
        return Err(ListenError::NoMemory);
    };
    let mut samples = big_f32(stt_mel::N_SAMPLES).ok_or(ListenError::NoMemory)?;
    samples.clear(); // keeps capacity; to_mono pushes within it
    let truncated = wav::to_mono_16k_f32(bytes, info, &mut samples, stt_mel::N_SAMPLES);
    let mut mel = big_f32(stt_mel::N_MELS * stt_mel::N_FRAMES).ok_or(ListenError::NoMemory)?;
    stt_mel::log_mel(&samples, &model.mel_filters, &mut mel);
    // The speaker's audio and its features are PHI-grade: zero our copies as
    // soon as they are consumed (the caller owns and clears its own buffer).
    samples.iter_mut().for_each(|v| *v = 0.0);
    drop(samples);
    let mut ids = Vec::new();
    let mut cancel_and_pet = || {
        crate::kernel::fault::pet_tick();
        cancel()
    };
    let r = model.transcribe(ws, &mel, &mut cancel_and_pet, &mut ids);
    mel.fill(0.0);
    ws.wipe();
    r.map_err(|e| match e {
        SttError::Cancelled => ListenError::Cancelled,
        SttError::BadPack => ListenError::BadPack,
    })?;
    let h = stt_pack_header::parse_header(pack).map_err(|_| ListenError::BadPack)?;
    let vocab = SttVocab::from_pack(pack, &h).map_err(|_| ListenError::BadPack)?;
    vocab.decode(&ids, out);
    Ok(ListenReport {
        tokens: ids.len() as u32,
        truncated,
    })
}

/// Read at most 16 MiB of `path` — 30 s of 16-bit PCM is ~5.6 MiB even at
/// 48 kHz stereo — with a fail-soft allocation (final review 2026-12-01: an
/// infallible whole-file read of a GiB-scale WAV reset the device), check
/// the read ACL, and transcribe it. Shared by the console verb and the
/// Python binding so both enforce the same limits.
pub fn listen_file(
    path: &str,
    out: &mut String,
    cancel: &mut dyn FnMut() -> bool,
) -> Result<ListenReport, ListenError> {
    const READ_CAP: usize = 16 * 1024 * 1024;
    ensure_loaded()?;
    if !crate::kernel::fs_acl::read_allowed(path) {
        return Err(ListenError::Read);
    }
    let Ok((crate::kernel::fs::NodeType::File, size)) = crate::kernel::fs::stat_path(path) else {
        return Err(ListenError::Read);
    };
    let want = usize::try_from(size).unwrap_or(usize::MAX).min(READ_CAP);
    let mut bytes: Vec<u8> = Vec::new();
    bytes
        .try_reserve_exact(want)
        .map_err(|_| ListenError::NoMemory)?;
    bytes.resize(want, 0);
    let mut got = 0usize;
    while got < want {
        match crate::kernel::fs::read_file_chunk_path(path, got, &mut bytes[got..]) {
            Ok(0) => break,
            Ok(n) => got += n,
            Err(_) => {
                bytes.fill(0);
                return Err(ListenError::Read);
            }
        }
    }
    bytes.truncate(got);
    let result = listen_bytes(&bytes, out, cancel);
    bytes.fill(0);
    result
}
