//! Compiled-in handbook content (pure data leaf).
//!
//! Moved verbatim out of `handbook.rs` (2026-10-26) so BOTH the kernel and
//! `build.rs` can consume it: the build script chunks + embeds this corpus
//! into the precomputed handbook index blob (`$OUT_DIR/handbook_index.bin`),
//! and the kernel bulk-loads that blob at boot instead of re-chunking.  The
//! `include_str!` paths below resolve against THIS file's real location, so
//! they work both in the kernel build and under `#[path]` inclusion from
//! `build.rs`.
//!
//! Pure-leaf rules: core-only, no alloc, no `crate::` imports, no crate
//! attributes.

/// One handbook topic: RAG path label, topic key for `handbook show`,
/// one-line blurb for `handbook list`, and the embedded Markdown body.
pub struct HandbookDoc {
    /// RAG chunk path label (`/handbook/<topic>.md`).  `handbook search`
    /// filters on this prefix; must fit `rag::CHUNK_PATH_LEN` (64).
    pub path: &'static str,
    /// Topic key as typed at the console (`handbook show models`).
    pub topic: &'static str,
    /// One-line summary for `handbook list`.
    pub blurb: &'static str,
    /// Full embedded Markdown body.
    pub body: &'static str,
}

macro_rules! doc {
    ($topic:literal, $blurb:literal) => {
        HandbookDoc {
            path: concat!("/handbook/", $topic, ".md"),
            topic: $topic,
            blurb: $blurb,
            body: include_str!(concat!("../../docs/ondevice_handbook/", $topic, ".md")),
        }
    };
}

/// All embedded topics, in `handbook list` order.  Keep each body ≤ 8 KiB:
/// larger topics inflate the RAG chunk count (256 B chunks) and make
/// `handbook show` dumps hostile to read on a serial console.
pub const DOCS: &[HandbookDoc] = &[
    doc!(
        "welcome",
        "what this OS is, first commands, where help lives"
    ),
    doc!(
        "console",
        "commands vs chat, history, agent chat reset, cancel keys"
    ),
    doc!(
        "rag",
        "rag build/query/answer, index persistence, knowledge graph"
    ),
    doc!(
        "models",
        "model registry, planner slot, llm route/verify, sampling"
    ),
    doc!(
        "remote",
        "remote LLM endpoints, priority routing, per-boot key caveat"
    ),
    doc!(
        "agent",
        "plan turns, plan bench, skills, custom tools, workflows"
    ),
    doc!("network", "net/wifi status, net-reach, firewall, ssh"),
    doc!(
        "firewall",
        "fw rules: add/del/enable, default-drop policy, save/load"
    ),
    doc!(
        "storage",
        "EFS2, per-boot encryption, model pack blobs, OTA"
    ),
    doc!(
        "python",
        "MicroPython VM, pip install/list/show/uninstall, shims"
    ),
    doc!(
        "python-api",
        "Python shim quick reference: imports, signatures, stubs, agent rules"
    ),
    doc!(
        "ota",
        "A/B slots, signed artifacts, rollback guard, replay protection"
    ),
    doc!(
        "medical",
        "FHIR R4, HL7 v2 + MLLP, DICOM, IEEE 11073, SMART on FHIR"
    ),
    doc!(
        "monitor",
        "patient monitor screens: open, change, save, vitals data, sensors"
    ),
    doc!(
        "audit",
        "audit chain, agent session manifests, PHI boundary"
    ),
    doc!(
        "troubleshooting",
        "degenerate output playbook, slow decode, load failures"
    ),
    doc!(
        "zero-trust",
        "zt pinning, revocation, scopes, why a connection was refused"
    ),
    doc!(
        "fault-response",
        "panic/hang reset, watchdog, SAFE-HOLD, reading the panic banner"
    ),
];

/// Path prefix shared by every handbook chunk in the RAG store;
/// `handbook search` filters hits on it.
pub const PATH_PREFIX: &str = "/handbook/";

/// The operator handbook (repo-root `HANDBOOK.md`), compiled into the
/// kernel image and indexed into the RAG store at boot (2026-09-11).
/// Deliberately NOT a [`HandbookDoc`]: at ~64 KiB it violates the 8 KiB
/// `handbook show` console-dump cap — it exists for retrieval (`rag query`
/// / `rag answer` / `handbook search`), not full-topic console dumps.
/// Ephemeral like the topics: re-indexed from the running binary at boot,
/// never persisted via `rag save`.
pub const OPERATOR_HANDBOOK_BODY: &str = include_str!("../../HANDBOOK.md");
/// RAG path label for the operator handbook chunks (fits
/// `rag::CHUNK_PATH_LEN` = 64 and the `/handbook/` search prefix).
pub const OPERATOR_HANDBOOK_PATH: &str = "/handbook/HANDBOOK.md";

/// Apply `f` to every handbook source document `(path, body)` in the
/// canonical order used by BOTH the build-time blob packer and the runtime
/// blob loader/live indexer: all topics in `DOCS` order, then the operator
/// handbook.  Single source of truth for the source-hash input order — keep
/// the two consumers drift-free by construction (2026-10-26).
pub fn for_each_source_doc(mut f: impl FnMut(&'static str, &'static str)) {
    for d in DOCS {
        f(d.path, d.body);
    }
    f(OPERATOR_HANDBOOK_PATH, OPERATOR_HANDBOOK_BODY);
}
