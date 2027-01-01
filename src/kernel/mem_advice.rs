//! What to do about memory, for `mem advise` (2026-12-31).
//!
//! `mem` prints the pools; an operator (board readout 2026-12-31: low heap
//! 77 % used, later 1859 MiB free with a largest block of 297) and the agent
//! both had to work out alone what that means and which command gives memory
//! back.  This leaf turns the same counters into findings and into the exact
//! console commands that help, cheapest loss first.  It decides nothing and
//! frees nothing: every `run:` line is an existing verb with its own tier.
//!
//! Nothing here moves a live buffer.  The kernel cannot relocate memory under
//! a pointer; "relocating" is releasing buffers that can be rebuilt (NPU
//! weight copies, parked models) and loading them again, which puts them side
//! by side.
//!
//! Pure leaf: no kernel deps, host-testable (`tests/kernel_unit_tests.rs`).

use alloc::string::String;
use core::fmt::Write as _;

const MIB: u64 = 1024 * 1024;

/// The low heap is tight under a quarter free: the same quarter
/// `llm_budget::staging_places` keeps free before NPU weights go high.
pub const HEAP_TIGHT_DIV: u64 = 4;
/// Pieces only matter when there is this much free memory to be in pieces.
pub const FRAGMENTED_MIN_FREE: u64 = 256 * MIB;
/// The model heap and the page pool are tight under an eighth free.
pub const POOL_TIGHT_DIV: u64 = 8;

/// All bytes.  `model_total == 0` = no high-DRAM model heap: the model packs
/// then lie in the low heap too.
#[derive(Clone, Copy, Debug, Default)]
pub struct Inputs {
    pub heap_total: u64,
    pub heap_free: u64,
    pub heap_largest: u64,
    pub frames_total: u64,
    pub frames_free: u64,
    pub model_total: u64,
    pub model_free: u64,
    /// Live NPU / GPU buffers inside the low heap.
    pub dma_low: u64,
    pub primary_loaded: bool,
    pub planner_loaded: bool,
    pub coder_loaded: bool,
    pub bad_frees: u64,
    /// The smallest size `mem pages` accepts now, when that is under the
    /// pool's present size (`resource::smallest_page_pool`); `None` on a
    /// build that cannot resize or when nothing can be given.
    pub pages_can_shrink_to: Option<u64>,
}

/// One finding.  The order of [`findings`] is the order they are printed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Finding {
    /// Under a quarter of the low heap is free.
    HeapTight,
    /// Enough free bytes in the low heap, but in small pieces.
    HeapFragmented,
    /// Under an eighth of the high-DRAM model heap is free.
    ModelTight,
    /// Under an eighth of the page pool is free.
    PagesTight,
    /// The allocator refused frees: a kernel bug, not a shortage.
    BadFrees,
}

/// A command that gives memory back, and what it costs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// `mem pages <MiB>`: unused pages go to the heap until the next start.
    /// Nothing loaded is lost, so it comes first.
    ShrinkPages(u64),
    /// `llm coder unload`: script / GUI writing goes to the primary model.
    UnloadCoder,
    /// `llm planner unload`: plans are written by the primary model.
    UnloadPlanner,
    /// `llm unload all`, then `llm open selected`: everything is released and
    /// the selected model comes back in one piece.
    Repack,
}

impl Action {
    pub fn command(self) -> &'static str {
        match self {
            Action::ShrinkPages(_) => "mem pages",
            Action::UnloadCoder => "llm coder unload",
            Action::UnloadPlanner => "llm planner unload",
            Action::Repack => "llm unload all, then llm open selected",
        }
    }

    pub fn cost(self) -> &'static str {
        match self {
            Action::ShrinkPages(_) => {
                "a camera, a second screen or a Python app then has less room until the next start"
            }
            Action::UnloadCoder => "scripts and GUIs are then written by the primary model",
            Action::UnloadPlanner => "plans are then written by the primary model",
            Action::Repack => "no local answers for the seconds the load takes",
        }
    }
}

pub fn findings(i: &Inputs) -> alloc::vec::Vec<Finding> {
    let mut out = alloc::vec::Vec::new();
    let heap_tight = i.heap_total > 0 && i.heap_free < i.heap_total / HEAP_TIGHT_DIV;
    if heap_tight {
        out.push(Finding::HeapTight);
    }
    if i.heap_free >= FRAGMENTED_MIN_FREE && i.heap_largest < i.heap_free / 2 {
        out.push(Finding::HeapFragmented);
    }
    if i.model_total > 0 && i.model_free < i.model_total / POOL_TIGHT_DIV {
        out.push(Finding::ModelTight);
    }
    if i.frames_total > 0 && i.frames_free < i.frames_total / POOL_TIGHT_DIV {
        out.push(Finding::PagesTight);
    }
    if i.bad_frees > 0 {
        out.push(Finding::BadFrees);
    }
    out
}

/// The commands that help with `found`, cheapest loss first, none twice.
///
/// With a model heap the coder slot holds nothing in the low heap (it never
/// stages for the NPU), so unloading it is offered for the low heap only on a
/// board where the packs lie there.
pub fn actions(i: &Inputs, found: &[Finding]) -> alloc::vec::Vec<Action> {
    let mut out = alloc::vec::Vec::new();
    let mut add = |a: Action| {
        if !out.contains(&a) {
            out.push(a);
        }
    };
    let any_loaded = i.primary_loaded || i.planner_loaded || i.coder_loaded;
    let packs_low = i.model_total == 0;
    for f in found {
        match f {
            Finding::HeapTight => {
                if let Some(to) = i.pages_can_shrink_to {
                    add(Action::ShrinkPages(to / MIB));
                }
                if i.coder_loaded && packs_low {
                    add(Action::UnloadCoder);
                }
                if i.planner_loaded {
                    add(Action::UnloadPlanner);
                }
            }
            Finding::ModelTight => {
                if i.coder_loaded {
                    add(Action::UnloadCoder);
                }
                if i.planner_loaded {
                    add(Action::UnloadPlanner);
                }
            }
            Finding::HeapFragmented => {
                if any_loaded {
                    add(Action::Repack);
                }
            }
            Finding::PagesTight | Finding::BadFrees => {}
        }
    }
    out
}

fn mib(b: u64) -> u64 {
    b / MIB
}

/// The `mem advise` text.  First line is the verdict (`ok` or the number of
/// findings), then one line per finding, then one `run:` line per command.
pub fn render(i: &Inputs, out: &mut String) {
    let found = findings(i);
    if found.is_empty() {
        let _ = writeln!(
            out,
            "mem: advise ok: nothing to do (heap {} of {} MiB free, largest block {})",
            mib(i.heap_free),
            mib(i.heap_total),
            mib(i.heap_largest)
        );
        return;
    }
    let _ = writeln!(out, "mem: advise {} finding(s)", found.len());
    for f in &found {
        match f {
            Finding::HeapTight => {
                let _ = writeln!(
                    out,
                    "mem: heap tight: {} of {} MiB free; {} MiB are NPU/GPU buffers, which must lie below 4 GiB",
                    mib(i.heap_free),
                    mib(i.heap_total),
                    mib(i.dma_low)
                );
            }
            Finding::HeapFragmented => {
                let _ = writeln!(
                    out,
                    "mem: heap in pieces: {} MiB free, largest block {} MiB; a buffer over that is refused",
                    mib(i.heap_free),
                    mib(i.heap_largest)
                );
            }
            Finding::ModelTight => {
                let _ = writeln!(
                    out,
                    "mem: model heap tight: {} of {} MiB free",
                    mib(i.model_free),
                    mib(i.model_total)
                );
            }
            Finding::PagesTight => {
                let _ = writeln!(
                    out,
                    "mem: page pool tight: {} of {} MiB free; close a camera, a second screen or a Python app",
                    mib(i.frames_free),
                    mib(i.frames_total)
                );
            }
            Finding::BadFrees => {
                let _ = writeln!(
                    out,
                    "mem: {} bad frees refused: a kernel bug, no command helps; please report",
                    i.bad_frees
                );
            }
        }
    }
    let acts = actions(i, &found);
    if acts.is_empty() {
        let _ = writeln!(out, "mem: no command gives memory back here");
    }
    for a in acts {
        if let Action::ShrinkPages(mb) = a {
            let _ = writeln!(out, "mem: run: {} {mb} ({})", a.command(), a.cost());
        } else {
            let _ = writeln!(out, "mem: run: {} ({})", a.command(), a.cost());
        }
    }
}
