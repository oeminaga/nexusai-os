//! On-device handbook — curated usage documentation compiled into the
//! kernel image and indexed into the RAG store at boot.
//!
//! Why compiled-in (2026-09-06): board images have no EFS2 seeding path
//! (only QEMU run-images stage a filesystem), and boards without the
//! provisioned-hmac FS-key strategy wipe the filesystem every boot — so
//! file-staged documentation would vanish exactly where it is needed
//! most.  `include_str!` costs ~108 KiB of image (topics + the operator
//! `HANDBOOK.md`) and behaves identically on QEMU and every board.
//!
//! Precomputed index (2026-10-26): the content itself lives in the pure
//! data leaf `handbook_data` (re-exported below), and the boot-time index
//! build — chunking + lexical embedding, deterministic FNV hashing, no LLM
//! — is performed at BUILD time by `build.rs` using the same pure chunker
//! (`rag_chunker`) and shipped in the image as `HANDBOOK_INDEX_BLOB`.
//! Boot then bulk-loads the blob (`rag::load_precomputed_handbook`, a
//! ~373 B/chunk memcpy + adjacency-link rebuild) instead of re-chunking;
//! the blob carries an FNV-1a source hash recomputed from the live
//! `handbook_data` bodies at load, so any blob/image skew falls back to
//! the live-indexing loop — a bad blob never breaks boot and never serves
//! stale text.
//!
//! Content lives in `docs/ondevice_handbook/<topic>.md` (English, curated,
//! terse, command-oriented).  Editing workflow: edit the Markdown, rebuild
//! — no image/FS staging step exists.  Host tests (`handbook_tests` in
//! `tests/kernel_unit_tests.rs`) pin the invariants below plus blob-vs-live
//! parity; keep them green when editing content.

// The handbook corpus lives in the pure leaf so build.rs can pack the
// precomputed index from the same source (see the header comment).  The
// re-export keeps the historical `handbook::{DOCS, PATH_PREFIX,
// OPERATOR_HANDBOOK_BODY, …}` paths working for callers and host tests.
pub use crate::kernel::handbook_data::{
    for_each_source_doc, HandbookDoc, DOCS, OPERATOR_HANDBOOK_BODY, OPERATOR_HANDBOOK_PATH,
    PATH_PREFIX,
};

/// Build-time precomputed RAG index of the handbook corpus, packed by
/// `build.rs` from `handbook_data` with the pure `rag_chunker`
/// splitter/embedder (~373 B per chunk: path + text + embedding).  Validated
/// at load against the live sources by FNV-1a source hash.
pub const HANDBOOK_INDEX_BLOB: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/handbook_index.bin"));

/// Index every embedded topic into the RAG store when (and only when) no
/// handbook chunks are present.  Called once at boot after
/// `rag::load_index()` (see main.rs) and on demand from the console
/// handlers.  Returns true when indexing ran.
///
/// 2026-09-06 staleness fix: the check is "handbook chunks present", NOT
/// "store non-empty" — a restored saved index must never suppress the
/// re-index.  Handbook chunks are ephemeral (blob-loaded or
/// `rag::index_bytes_ephemeral`) and are excluded from both `save_index`
/// and `load_index`, so the text served always comes from the RUNNING
/// binary.  (Incident: a `rag save` from an older build restored outdated
/// handbook text at boot, shadowing the current content — and its stale
/// doc example hijacked a medical chat question into a doc answer.)
///
/// 2026-10-26: the fast path bulk-loads the build-time precomputed blob
/// (`HANDBOOK_INDEX_BLOB`); on ANY validation failure (corrupt or
/// source-hash-mismatched blob, store too full) it falls back to the
/// original live chunk+embed loop — boot never depends on blob/image skew.
///
/// Deliberately no `save_index()` here: persisting would recreate the
/// staleness channel, and the boot-time EFS2 write landed on the SD before
/// the deferred model autoload, after which the board's first large DWMMC
/// pack read failed repeatedly.  Keep the boot path read-only.
pub fn ensure_indexed() -> bool {
    if crate::kernel::rag::has_path_prefix(PATH_PREFIX.as_bytes()) {
        return false;
    }
    if !crate::kernel::rag::load_precomputed_handbook(HANDBOOK_INDEX_BLOB) {
        for d in DOCS {
            crate::kernel::rag::index_bytes_ephemeral(d.path.as_bytes(), d.body.as_bytes());
        }
        crate::kernel::rag::index_bytes_ephemeral(
            OPERATOR_HANDBOOK_PATH.as_bytes(),
            OPERATOR_HANDBOOK_BODY.as_bytes(),
        );
    }
    crate::kernel::rag::kg_rebuild();
    true
}

/// Look up a topic by key (exact match on the lowercase topic name).
pub fn topic_doc(topic: &str) -> Option<&'static HandbookDoc> {
    DOCS.iter().find(|d| d.topic == topic)
}
