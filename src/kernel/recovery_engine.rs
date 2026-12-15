//! Source-agnostic recovery engine spine (Phase P1).
//!
//! Pure logic only: no I/O, no allocation, no hardware deps, so it is unit
//! tested on the host via `#[path]` inclusion in `tests/kernel_unit_tests.rs`.
//! Adapters in cli.rs translate concrete failures into `RecoveryEvent` and act
//! on `RecoveryDecision`.
#![allow(dead_code)] // populated across P1..P4

/// Where a failure originated. P1 implements only `PythonScript` end-to-end; the
/// other variants exist so the spine's signatures are stable for P2..P4.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RecoverySource {
    PythonScript,
    ShellScript,
    SystemOp,
    OsRuntime,
    KernelFault,
}

/// When the failure is observed relative to the session.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RecoveryTiming {
    InSessionSync,
    InSessionAsync,
    PostReboot,
}

/// Classifier output. `Deterministic` = a known error with a known remedy that
/// the deterministic templates / `_with_retry` path can fix without the LLM.
/// `Complex` = unknown / needs judgement → LLM tier.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ErrorClass {
    Deterministic,
    Complex,
    Unrecoverable, // e.g. KernelFault: diagnose-only, never re-run
}

/// Engine state for one recovery episode.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RecoveryPhase {
    Classifying,
    AutoFixing,
    Diagnosing, // LLM
    AwaitingUser,
    ReRunning,
    Resolved,
    GaveUp,
    NeedRemote, // complex + no remote LLM configured (G5)
}

/// Case-insensitive substring search over ASCII bytes.
fn contains_ci(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || needle.len() > haystack.len() {
        return needle.is_empty();
    }
    let eq_ci = |a: u8, b: u8| a.eq_ignore_ascii_case(&b);
    for start in 0..=haystack.len() - needle.len() {
        if haystack[start..start + needle.len()]
            .iter()
            .zip(needle.iter())
            .all(|(&h, &n)| eq_ci(h, n))
        {
            return true;
        }
    }
    false
}

/// Known deterministic-fixable error markers (Python tier). These mirror the
/// error shapes the existing retry prompt already enumerates (cli.rs ~12810)
/// and the GUI structure linter reasons (cli.rs ~10798).
const DETERMINISTIC_MARKERS: &[&[u8]] = &[
    b"SyntaxError",
    b"IndentationError",
    b"NameError",
    b"TabError",
    b"missing required gui structure",
    b"app.run()",
    b"app.add(",
    b"incompatible",
    b"non-runnable",
    b"fw add:",
    b"bad src address",
    b"bad dst address",
    b"rule table full",
    b"unknown command",
    b"shell script command failed",
    b"expected protocol",
];

/// Classify a failure into a remediation tier.
pub fn classify(source: RecoverySource, detail: &[u8]) -> ErrorClass {
    if matches!(source, RecoverySource::KernelFault) {
        return ErrorClass::Unrecoverable;
    }
    for marker in DETERMINISTIC_MARKERS {
        if contains_ci(detail, marker) {
            return ErrorClass::Deterministic;
        }
    }
    ErrorClass::Complex
}

/// Dynamic per-episode autonomy budget. `silent_autofix` = how many fixes to
/// attempt without involving the user; `ask_after` = attempt index at which to
/// stop and ask. Both small and bounded so the loop always terminates.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Budget {
    pub silent_autofix: u8,
    pub ask_after: u8,
}

/// Compute the dynamic budget from source + class (spec G4). Privileged system
/// operations never silent-retry. Kernel faults have nothing to retry.
pub fn retry_budget(source: RecoverySource, class: ErrorClass) -> Budget {
    match (source, class) {
        (RecoverySource::KernelFault | RecoverySource::SystemOp, _)
        | (_, ErrorClass::Unrecoverable) => Budget {
            silent_autofix: 0,
            ask_after: 0,
        },
        (_, ErrorClass::Deterministic) => Budget {
            silent_autofix: 2,
            ask_after: 2,
        },
        (_, ErrorClass::Complex) => Budget {
            silent_autofix: 0,
            ask_after: 1,
        },
    }
}

/// External signal driving a transition. The adapter supplies this each tick.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RecoveryStep {
    Begin,      // enter the engine for a fresh event
    Succeeded,  // the last fix/run succeeded
    Failed,     // the last fix/run failed
    NoRemote,   // complex tier but no remote LLM configured (G5)
    UserRetry,  // user asked to retry / accepted the proposed fix
    UserCancel, // user cancelled
}

/// Action verbs that make a GUI-input request specific enough to build without
/// asking. If a request references inputs/fields but names no action, we ask.
const GUI_ACTION_VERBS: &[&[u8]] = &[
    b"print",
    b"show",
    b"display",
    b"store",
    b"save",
    b"send",
    b"append",
    b"log",
    b"echo",
    b"count",
    b"sum",
    b"validate",
];

/// True when a GUI-script request is too vague to synthesize directly and the
/// agent should ask one clarifying question first (spec G1). Heuristic: the
/// request must name at least one concrete action to take with the input.
pub fn gui_script_request_is_underspecified(task_desc: &[u8]) -> bool {
    // Very short requests are always underspecified.
    let trimmed_len = task_desc
        .iter()
        .filter(|b| !b.is_ascii_whitespace())
        .count();
    if trimmed_len < 8 {
        return true;
    }
    for verb in GUI_ACTION_VERBS {
        if contains_ci(task_desc, verb) {
            return false;
        }
    }
    true
}

/// Pure transition. `attempt` is the count of fix attempts made so far.
pub fn next_phase(
    phase: RecoveryPhase,
    class: ErrorClass,
    budget: Budget,
    attempt: u8,
    step: RecoveryStep,
) -> RecoveryPhase {
    use RecoveryPhase::{
        AutoFixing, AwaitingUser, Classifying, Diagnosing, GaveUp, NeedRemote, ReRunning, Resolved,
    };
    use RecoveryStep::{Begin, Failed, NoRemote, Succeeded, UserCancel, UserRetry};
    match phase {
        Classifying => match (class, step) {
            (ErrorClass::Unrecoverable, _) => GaveUp,
            (ErrorClass::Complex, NoRemote) => NeedRemote,
            (ErrorClass::Complex, _) => Diagnosing,
            (ErrorClass::Deterministic, _) => AutoFixing,
        },
        AutoFixing => match step {
            Succeeded => Resolved,
            UserCancel => GaveUp,
            // Failed / Begin / NoRemote / UserRetry: another fix attempt while
            // budget remains, otherwise stop and ask the user.
            _ => {
                if attempt >= budget.ask_after {
                    AwaitingUser
                } else {
                    AutoFixing
                }
            }
        },
        Diagnosing => match step {
            NoRemote => NeedRemote,
            // Succeeded lands on AwaitingUser too: always preview complex fixes.
            UserCancel => GaveUp,
            _ => AwaitingUser,
        },
        AwaitingUser => match step {
            UserRetry => ReRunning,
            UserCancel => GaveUp,
            _ => AwaitingUser,
        },
        ReRunning => match step {
            Succeeded => Resolved,
            UserCancel => GaveUp,
            _ => Classifying, // re-classify the new failure
        },
        // Terminal states stay put.
        Resolved | GaveUp | NeedRemote => phase,
    }
}
