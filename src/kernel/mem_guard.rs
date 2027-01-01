//! The agent's background watch on memory (2026-12-31, owner: "if the OS is
//! close to mem outrun the agent should step in").
//!
//! `mem advise` answers when somebody asks.  This is the rule for the agent's
//! own ticks: when a pool stays nearly full, give memory back one step at a
//! time, cheapest loss first, and stop before the model people are talking
//! to.  Pure leaf: the glue (`agent_control::act_on_memory_shortage`) reads
//! the pools, asks [`Guard::step`] once a second and carries out what it says.
//!
//! What it never does: unload the primary model, stop an app, close a camera,
//! or unload anything while a model is in use.  When nothing is left it says
//! so once and a person decides.
//!
//! Host tests: `mem_guard_tests` in `tests/kernel_unit_tests.rs`.

/// The heap is short under a tenth free.  A quarter is normal with a 1.5B
/// model's NPU weights loaded (5 Plus 2026-12-31: 22 % free), so the quarter
/// of `mem advise` would act on a healthy board.
pub const HEAP_SHORT_DIV: u64 = 10;
/// The model heap is short under a sixteenth free.
pub const MODEL_SHORT_DIV: u64 = 16;
/// A shortage must last this long before the first step: a model load passes
/// through a full heap for a few seconds and gives most of it back.
pub const HOLD_SECS: u64 = 10;
/// Between two steps, so the counters show what the last one gave.
pub const COOLDOWN_SECS: u64 = 30;

/// All bytes.  `model_total == 0` = no model heap: the packs lie in the heap.
#[derive(Clone, Copy, Debug, Default)]
pub struct Reading {
    pub heap_total: u64,
    pub heap_free: u64,
    pub model_total: u64,
    pub model_free: u64,
    /// Smallest size the page pool can shrink to now, when under its size.
    pub pages_can_shrink_to: Option<u64>,
    pub planner_loaded: bool,
    pub coder_loaded: bool,
    /// An inference, a background job or a Python app may be using a model.
    pub model_busy: bool,
}

impl Reading {
    pub fn heap_short(&self) -> bool {
        self.heap_total > 0 && self.heap_free < self.heap_total / HEAP_SHORT_DIV
    }

    pub fn model_short(&self) -> bool {
        self.model_total > 0 && self.model_free < self.model_total / MODEL_SHORT_DIV
    }
}

/// What the agent's autonomy allows; the tiers of the same console commands
/// (`mem pages <MiB>` and `llm planner unload` Staged, `llm coder unload` Full).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum May {
    Off,
    /// Says what it would do, once per shortage.
    Advise,
    Staged,
    Full,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Make the page pool this many bytes large; the heap gets the rest.
    ShrinkPages(u64),
    UnloadCoder,
    UnloadPlanner,
}

impl Step {
    /// Fixed label for journal and log rows.
    pub fn label(self) -> &'static str {
        match self {
            Step::ShrinkPages(_) => "pages-to-heap",
            Step::UnloadCoder => "coder-unloaded",
            Step::UnloadPlanner => "planner-unloaded",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    Do(Step),
    /// Autonomy is advisory: this is what would help.
    Advise(Step),
    /// Still short and nothing left that the agent may give back.
    NothingLeft,
}

/// The step that helps now, by what is short, cheapest loss first.  `None`
/// with `waiting` set = a step exists but a model is in use.
fn next_step(r: &Reading, may: May, waiting: &mut bool) -> Option<Step> {
    if r.heap_short() {
        if let Some(to) = r.pages_can_shrink_to {
            return Some(Step::ShrinkPages(to));
        }
    }
    // With a model heap the coder holds nothing in the low heap.
    let coder_helps = r.coder_loaded && (r.model_short() || r.model_total == 0);
    let coder_allowed = matches!(may, May::Advise | May::Full);
    let step = if coder_helps && coder_allowed {
        Step::UnloadCoder
    } else if r.planner_loaded {
        Step::UnloadPlanner
    } else {
        return None;
    };
    if r.model_busy {
        *waiting = true;
        return None;
    }
    Some(step)
}

/// One shortage from its first sighting to its end.
#[derive(Clone, Copy, Debug, Default)]
pub struct Guard {
    short_since: Option<u64>,
    last_step: Option<u64>,
    advised: bool,
    said_nothing_left: bool,
    /// Steps carried out since the start.
    pub steps: u32,
    /// Shortages seen since the start.
    pub shortages: u32,
}

impl Guard {
    pub const fn new() -> Self {
        Self {
            short_since: None,
            last_step: None,
            advised: false,
            said_nothing_left: false,
            steps: 0,
            shortages: 0,
        }
    }

    pub fn short_now(&self) -> bool {
        self.short_since.is_some()
    }

    /// Called about once a second.  At most one decision per call; after a
    /// `Do` the caller carries the step out before the next call.
    pub fn step(&mut self, r: &Reading, may: May, now_sec: u64) -> Option<Decision> {
        if !(r.heap_short() || r.model_short()) {
            self.short_since = None;
            self.advised = false;
            self.said_nothing_left = false;
            return None;
        }
        let since = match self.short_since {
            Some(s) => s,
            None => {
                self.short_since = Some(now_sec);
                self.shortages = self.shortages.saturating_add(1);
                now_sec
            }
        };
        if may == May::Off || now_sec.saturating_sub(since) < HOLD_SECS {
            return None;
        }
        if self
            .last_step
            .is_some_and(|t| now_sec.saturating_sub(t) < COOLDOWN_SECS)
        {
            return None;
        }
        let mut waiting = false;
        let Some(step) = next_step(r, may, &mut waiting) else {
            if waiting || self.said_nothing_left {
                return None;
            }
            self.said_nothing_left = true;
            return Some(Decision::NothingLeft);
        };
        if may == May::Advise {
            if self.advised {
                return None;
            }
            self.advised = true;
            return Some(Decision::Advise(step));
        }
        self.last_step = Some(now_sec);
        self.steps = self.steps.saturating_add(1);
        Some(Decision::Do(step))
    }
}
