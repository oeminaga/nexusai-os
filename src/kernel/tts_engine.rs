//! Board wiring for Milestone 1 TTS: disk-blob pack loading + global model
//! state + text → 48 kHz PCM glue. Target-side (uses `crate::kernel::*`,
//! drivers, `alloc`) — mirrors `llm_engine.rs`'s disk-blob loader and global
//! state guard exactly (`load_pack_from_disk_blob`, `GlobalEngine`,
//! `InferGuard`) so the two engines read the same on-disk convention and the
//! same board block backend selection.
//!
//! ## On-disk blob layout (written by `tools/append_pack_to_image.py`)
//!   LBA `TTS_BLOB_LBA`      : 512-byte header sector
//!                            [0..12)  magic = b"NXTTSPK1BLOB"
//!                            [12..16) reserved (zeros)
//!                            [16..24) `pack_bytes` (u64 little-endian)
//!                            [24..32) reserved (zeros)
//!                            [32..512) zero pad
//!   LBA `TTS_BLOB_LBA` + 1 ..: contiguous `.nxtts` pack bytes (zero-padded
//!                              to 512)
//!
//! `.nxtts` packs are RAM-resident and small (≤ 64 MiB; Piper voices are
//! tens of MB) compared to the multi-GB LLM packs `llm_engine.rs` streams,
//! so the whole pack is read into one `Box<[u8]>` — no windowed/streamed
//! read path is needed here.

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use crate::kernel::pcm::{resample_22k05_to_48k, PcmSink};
use crate::kernel::tts_infer::{TtsError, TtsModel, TtsWorkspace, MAX_PHONEMES};
use crate::kernel::tts_pack_header;
use crate::kernel::tts_text::text_to_phoneme_ids;

// `disk-blob:` TTS pack reads route through the board's DWMMC microSD
// controller on RK3588 `board-local-llm` builds (there is no virtio-blk on
// the board), mirroring `llm_engine.rs`'s backend selection exactly so both
// engines agree on which device the blob lives on.
#[cfg(feature = "board-local-llm")]
use crate::drivers::blk_dwmmc as diskblk;
#[cfg(not(feature = "board-local-llm"))]
use crate::drivers::blk_virtio as diskblk;

/// Boot microSD LBA (compile-time string) where `stage-tts-blob` /
/// `tools/append_pack_to_image.py --magic NXTTSPK1BLOB` writes the voice
/// pack blob. Baked by `build.rs` from `NEXUSAI_TTS_DISK_BLOB_LBA` (default
/// 2097152 sectors = 1 GiB into the disk — clear of the LLM blob's default
/// at 262144 sectors / 128 MiB) so the SD image tool and the kernel loader
/// always agree.
pub const TTS_BLOB_LBA_STR: &str = env!("NEXUSAI_TTS_DISK_BLOB_LBA");

/// Header sector magic written by `tools/append_pack_to_image.py --magic
/// NXTTSPK1BLOB`, followed by `u32 reserved` + `u64 pack_bytes_le` +
/// `u64 reserved`, padded with zeroes out to 512 bytes.
const BLOB_HEADER_MAGIC: &[u8; 12] = b"NXTTSPK1BLOB";

/// Cap to refuse absurd/corrupted size declarations. Piper voices in this
/// pipeline are tens of MB; 64 MiB leaves generous headroom while still
/// catching a torn/garbage header before a runaway allocation.
const BLOB_MAX_PACK_BYTES: usize = 64 * 1024 * 1024;

fn tts_blob_lba() -> u64 {
    // Baked by build.rs from an env validated to parse as u64 (falls back to
    // "262144"-style default only if the env was absent/invalid at build
    // time); a bad bake here is a build-time bug, not a runtime one, so a
    // parse failure at runtime falls back to the documented default LBA.
    TTS_BLOB_LBA_STR.parse::<u64>().unwrap_or(2_097_152)
}

/// Loaded voice pack + the header fields the CLI's `say status` wants,
/// cached at load time so status queries don't reparse the directory.
struct LoadedTts {
    pack: Box<[u8]>,
    sample_rate: u32,
    phoneme_count: u32,
    hidden_dim: u32,
    tensor_count: u32,
    /// `now_ticks` passed to `load_from_disk_blob` at load time (telemetry
    /// only; mirrors `EngineState::last_infer_ticks` in `llm_engine.rs`).
    #[allow(dead_code)]
    loaded_at_ticks: u64,
}

/// Snapshot returned by [`status`] for `say status`.
#[derive(Clone, Copy)]
pub struct TtsStatus {
    pub sample_rate: u32,
    pub phoneme_count: u32,
    pub hidden_dim: u32,
    pub tensor_count: u32,
}

struct GlobalTts {
    inner: UnsafeCell<Option<LoadedTts>>,
}

// SAFETY: all access goes through `with_ref`/`with_mut`, and cross-core
// mutation is serialized by `TtsGuard` (below) exactly as `llm_engine.rs`
// serializes `GlobalEngine` access with `InferGuard`.
unsafe impl Sync for GlobalTts {}

impl GlobalTts {
    const fn new() -> Self {
        Self {
            inner: UnsafeCell::new(None),
        }
    }

    fn with_mut<R>(&self, f: impl FnOnce(&mut Option<LoadedTts>) -> R) -> R {
        let state = unsafe { &mut *self.inner.get() };
        f(state)
    }

    fn with_ref<R>(&self, f: impl FnOnce(&Option<LoadedTts>) -> R) -> R {
        let state = unsafe { &*self.inner.get() };
        f(state)
    }
}

static TTS: GlobalTts = GlobalTts::new();

// --- Cross-core guard, mirroring llm_engine.rs's INFER_LOCK/InferGuard -----
static TTS_LOCK: AtomicBool = AtomicBool::new(false);
/// Aff0 of the CPU currently holding `TTS_LOCK`, plus an "unlocked" sentinel.
const TTS_LOCK_NO_HOLDER: u8 = 0xFF;
static TTS_LOCK_HOLDER: AtomicU8 = AtomicU8::new(TTS_LOCK_NO_HOLDER);

/// Wall-clock cap for waiting on `TTS_LOCK`, mirroring `INFER_LOCK_WAIT_SECS`.
/// One-shot synthesis is capped at ~3 s of audio, so a well-behaved holder
/// releases quickly; this bound only protects against a stuck/crashed
/// holder on another core.
const TTS_LOCK_WAIT_SECS: u64 = 30;

#[inline]
fn current_aff0() -> u8 {
    let mpidr: u64;
    // SAFETY: mpidr_el1 is a read-only system register accessible at EL1;
    // the kernel always runs at EL1.
    unsafe {
        core::arch::asm!("mrs {0}, mpidr_el1", out(reg) mpidr, options(nomem, nostack));
    }
    ((mpidr & 0xFF) | ((mpidr >> 8) & 0xFF)) as u8
}

struct TtsGuard;

impl TtsGuard {
    fn acquire() -> Result<Self, TtsError> {
        let me = current_aff0();
        if TTS_LOCK_HOLDER.load(Ordering::Acquire) == me && TTS_LOCK.load(Ordering::Acquire) {
            // Reentrancy from the same hart would otherwise deadlock.
            return Err(TtsError::LockBusy);
        }

        let start = crate::arch::aarch64::counter_value();
        let freq = crate::arch::aarch64::counter_frequency_hz().max(1);
        let deadline_cycles = freq.saturating_mul(TTS_LOCK_WAIT_SECS);

        loop {
            if TTS_LOCK
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                TTS_LOCK_HOLDER.store(me, Ordering::Release);
                return Ok(Self);
            }
            let elapsed = crate::arch::aarch64::counter_value().wrapping_sub(start);
            if elapsed >= deadline_cycles {
                return Err(TtsError::LockBusy);
            }
            core::hint::spin_loop();
        }
    }
}

impl Drop for TtsGuard {
    fn drop(&mut self) {
        TTS_LOCK_HOLDER.store(TTS_LOCK_NO_HOLDER, Ordering::Release);
        TTS_LOCK.store(false, Ordering::Release);
    }
}

/// True once a voice pack has been loaded via [`load_from_disk_blob`].
pub fn is_loaded() -> bool {
    let Ok(_guard) = TtsGuard::acquire() else {
        return false;
    };
    TTS.with_ref(core::option::Option::is_some)
}

/// Snapshot of the loaded pack's header fields, or `None` if nothing is
/// loaded — backs `say status`.
pub fn status() -> Option<TtsStatus> {
    let _guard = TtsGuard::acquire().ok()?;
    TTS.with_ref(|slot| {
        slot.as_ref().map(|l| TtsStatus {
            sample_rate: l.sample_rate,
            phoneme_count: l.phoneme_count,
            hidden_dim: l.hidden_dim,
            tensor_count: l.tensor_count,
        })
    })
}

/// Read the `NXTTSPK1BLOB` header + pack body at `TTS_BLOB_LBA` and stash
/// the parsed pack in global state. Silent-progress convenience wrapper
/// around [`load_from_disk_blob_with_progress`] (mirrors
/// `llm_engine::load_pack_from_disk_blob`'s relationship to its
/// `_with_progress` sibling).
pub fn load_from_disk_blob(now_ticks: u64) -> Result<(), TtsError> {
    load_from_disk_blob_with_progress(now_ticks, &mut |_, _, _| {})
}

/// As [`load_from_disk_blob`], but calls `on_phase(phase, done, total)` as
/// the read progresses so a caller (the CLI) can render a progress line.
pub fn load_from_disk_blob_with_progress(
    now_ticks: u64,
    on_phase: &mut dyn FnMut(&str, u64, u64),
) -> Result<(), TtsError> {
    const CHUNK_SECTORS: usize = (1024 * 1024) / diskblk::SECTOR_SIZE;

    const CHUNK_BYTES: usize = CHUNK_SECTORS * diskblk::SECTOR_SIZE;

    let start_lba = tts_blob_lba();
    let capacity = diskblk::capacity_sectors().ok_or(TtsError::DiskReadFailed)?;
    if start_lba >= capacity {
        return Err(TtsError::DiskReadFailed);
    }

    let header_lba: usize = start_lba.try_into().map_err(|_| TtsError::DiskReadFailed)?;
    let mut header = [0u8; diskblk::SECTOR_SIZE];
    diskblk::read_block(header_lba, &mut header).map_err(|()| TtsError::DiskReadFailed)?;

    if &header[..BLOB_HEADER_MAGIC.len()] != BLOB_HEADER_MAGIC {
        return Err(TtsError::BlobInvalid);
    }
    // Layout: [12]magic | [4]reserved | [8]pack_bytes_le | ...
    let pack_bytes_field: [u8; 8] = header[16..24]
        .try_into()
        .map_err(|_| TtsError::BlobInvalid)?;
    let pack_bytes_u64 = u64::from_le_bytes(pack_bytes_field);
    let pack_bytes: usize = pack_bytes_u64
        .try_into()
        .map_err(|_| TtsError::BlobInvalid)?;
    if pack_bytes == 0 || pack_bytes > BLOB_MAX_PACK_BYTES {
        return Err(TtsError::BlobInvalid);
    }

    let sector_count = pack_bytes.div_ceil(diskblk::SECTOR_SIZE);
    let needed_capacity = (header_lba as u64) + 1 + sector_count as u64;
    if needed_capacity > capacity {
        return Err(TtsError::DiskReadFailed);
    }

    // Fail-soft allocation: a corrupted/oversized size field returns a clean
    // `AllocFailed` instead of panicking the kernel via `handle_alloc_error`
    // (same discipline as `llm_engine::load_pack_from_disk_blob_with_progress`).
    let mut pack: Vec<u8> = Vec::new();
    pack.try_reserve_exact(pack_bytes)
        .map_err(|_| TtsError::AllocFailed)?;
    pack.resize(pack_bytes, 0);

    let total = pack_bytes as u64;
    let mut written = 0usize;
    let mut next_lba = header_lba + 1;
    // Fail-soft scratch allocation, matching this function's invariant that
    // no path panics the kernel via `handle_alloc_error` on heap exhaustion.
    let mut scratch: Vec<u8> = Vec::new();
    scratch
        .try_reserve_exact(CHUNK_BYTES)
        .map_err(|_| TtsError::OutOfMemory)?;
    scratch.resize(CHUNK_BYTES, 0);
    while written < pack_bytes {
        let remaining = pack_bytes - written;
        let request_bytes = remaining.min(CHUNK_BYTES);
        let request_sectors = request_bytes.div_ceil(diskblk::SECTOR_SIZE);
        let request_padded = request_sectors * diskblk::SECTOR_SIZE;
        diskblk::read_blocks(next_lba, &mut scratch[..request_padded])
            .map_err(|()| TtsError::DiskReadFailed)?;
        pack[written..written + request_bytes].copy_from_slice(&scratch[..request_bytes]);
        written += request_bytes;
        next_lba += request_sectors;
        on_phase("read-progress", written as u64, total);
    }
    debug_assert_eq!(written, pack_bytes);

    let pack = pack.into_boxed_slice();

    // Validate the header fields via the leaf parser, then run a full
    // `TtsModel::parse` so a corrupt directory/tensor table is caught here
    // rather than surfacing later mid-synthesis.
    let hdr = tts_pack_header::parse_tts_header(&pack).map_err(TtsError::from)?;
    let _ = TtsModel::parse(&pack)?;
    // The resampler (`resample_22k05_to_48k`) and the decoder's architecture
    // constants (`tts_infer::DEC_UPSAMPLE`, hop size, etc.) are baked for this
    // voice's native 22050 Hz — a pack declaring a different rate would
    // silently mis-resample rather than fail loudly, so reject it here.
    if hdr.sample_rate != 22050 {
        return Err(TtsError::BlobInvalid);
    }
    on_phase("parse-ok", total, total);

    let loaded = LoadedTts {
        pack,
        sample_rate: hdr.sample_rate,
        phoneme_count: hdr.phoneme_count,
        hidden_dim: hdr.hidden_dim,
        tensor_count: hdr.tensor_count,
        loaded_at_ticks: now_ticks,
    };

    let _guard = TtsGuard::acquire()?;
    TTS.with_mut(|slot| *slot = Some(loaded));
    Ok(())
}

/// Text → speech → `sink`. Wires `text_to_phoneme_ids` → `synthesize`
/// (seeded from the caller's tick read, so consecutive calls don't draw the
/// same noise) → resample 22050 Hz → 48000 Hz → `sink.write`. Returns the
/// number of 48 kHz samples written. Requires a prior successful
/// [`load_from_disk_blob`]; returns [`TtsError::NotLoaded`] otherwise.
pub fn say(
    text: &[u8],
    sink: &mut dyn PcmSink,
    mut uart_progress: Option<&mut dyn FnMut(&str)>,
) -> Result<u32, TtsError> {
    let _guard = TtsGuard::acquire()?;

    TTS.with_ref(|slot| -> Result<u32, TtsError> {
        let loaded = slot.as_ref().ok_or(TtsError::NotLoaded)?;
        // Re-parse the directory view over the resident pack bytes; parsing
        // is a cheap directory scan (no tensor dequant happens until the
        // model is actually walked by `synthesize`), so there is no benefit
        // to caching a self-referential `TtsModel<'a>` in global state.
        let model = TtsModel::parse(&loaded.pack).map_err(|_| TtsError::BlobInvalid)?;

        // Fail-soft allocations throughout this path: `say` must never
        // panic the kernel on heap exhaustion — every failure surfaces as a
        // typed `TtsError` printed by the CLI.
        let mut ids: Vec<i64> = Vec::new();
        ids.try_reserve_exact(MAX_PHONEMES)
            .map_err(|_| TtsError::OutOfMemory)?;
        ids.resize(MAX_PHONEMES, 0);
        let n = text_to_phoneme_ids(text, &mut ids);
        let ids = &ids[..n];

        let mut ws = TtsWorkspace::try_for_model(&model, n.max(1))?;

        if let Some(cb) = uart_progress {
            cb("synthesizing");
        }

        if sink.start(48_000).is_err() {
            return Err(TtsError::SinkUnavailable);
        }

        // Whole-utterance emit buffer at the model's native rate: the
        // one-shot ~3 s cap (`tts_infer::MAX_DEC_FRAMES`) bounds this to a
        // few tens of KB, so buffering the full utterance before the single
        // whole-buffer resample call (see `pcm::resample_22k05_to_48k`'s
        // doc comment) is cheap and avoids inventing cross-call phase state.
        // Both buffers are pre-reserved fail-soft to their hard caps
        // (MAX_DEC_FRAMES·256 samples @22k05; ×48000/22050 +1 @48k) so the
        // extend/resample growth below can never hit `handle_alloc_error`.
        let max_22k = crate::kernel::tts_infer::MAX_DEC_FRAMES * 256;
        let max_48k = (max_22k as u64 * 48_000 / 22_050) as usize + 1;
        let mut pcm22k: Vec<i16> = Vec::new();
        pcm22k
            .try_reserve_exact(max_22k)
            .map_err(|_| TtsError::OutOfMemory)?;
        let mut pcm48k: Vec<i16> = Vec::new();
        pcm48k
            .try_reserve_exact(max_48k)
            .map_err(|_| TtsError::OutOfMemory)?;
        let synth_result = model.synthesize(ids, seed_from_ticks(), &mut ws, &mut |chunk| {
            pcm22k.extend_from_slice(chunk);
        });

        if let Err(e) = synth_result {
            sink.stop();
            return Err(e);
        }

        resample_22k05_to_48k(&pcm22k, &mut pcm48k);
        let write_result = sink.write(&pcm48k);
        sink.stop();
        write_result.map_err(|()| TtsError::SinkUnavailable)?;

        Ok(pcm48k.len() as u32)
    })
}

fn seed_from_ticks() -> u64 {
    crate::arch::aarch64::counter_value()
}
