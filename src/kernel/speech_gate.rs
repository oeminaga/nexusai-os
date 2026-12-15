//! Who may turn the microphone on (2026-12-02) — pure leaf, host-tested in
//! `tests/stt_tests.rs`; glue in `speech_policy.rs`.
//!
//! Owner decision (2026-12-02): voice capture is activated only from Python
//! or verified apps, under a production-controlled switch.  Three checks,
//! reported in this order so the operator gets one clear reason:
//!   1. the device master switch `speech ambient on|off` (operator-only,
//!      audited, persisted; default baked at build time, OFF unless the
//!      production image says otherwise);
//!   2. the caller holds the sandbox `Microphone` capability (the console
//!      script set has it; any other app only through a signed NSMF
//!      manifest grant);
//!   3. a script the agent started records only under autonomy Full;
//!   4. push-to-talk unless the app holds the separate signed
//!      `AmbientListen` grant: without it, capture may start only within
//!      `HUMAN_WINDOW_S` of a person's key press or screen tap (2026-12-02),
//!      so a script cannot keep the microphone open in the background.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    AmbientOff,
    NoCapability,
    AgentNeedsFull,
    NeedsAmbientGrant,
}

/// How recent a person's key press / tap must be for push-to-talk.
pub const HUMAN_WINDOW_S: u64 = 5;

/// Whether the last human input (counter ticks, `None` = none since boot)
/// is within `HUMAN_WINDOW_S` of `now`.
#[must_use]
pub fn human_recent(last: Option<u64>, now: u64, freq_hz: u64) -> bool {
    last.is_some_and(|t| now.wrapping_sub(t) <= HUMAN_WINDOW_S * freq_hz.max(1))
}

impl Refusal {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AmbientOff => "microphone is off on this device (operator: speech ambient on)",
            Self::NoCapability => "this app has no Microphone grant (needs a signed manifest)",
            Self::AgentNeedsFull => "an agent-started script may record only under autonomy Full",
            Self::NeedsAmbientGrant => {
                "push-to-talk only: start right after a key press or tap, or the app needs a signed AmbientListen grant"
            }
        }
    }
}

/// The caller of a capture request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Who {
    /// Holds the sandbox `Microphone` capability.
    pub capability: bool,
    /// Started by the agent (not a person at the console).
    pub agent: bool,
    /// Agent autonomy is Full.
    pub autonomy_full: bool,
    /// A person pressed a key or tapped within `HUMAN_WINDOW_S`.
    pub human_recent: bool,
    /// Holds the signed `AmbientListen` capability (continuous listening).
    pub ambient_grant: bool,
}

pub fn decide(ambient_on: bool, who: Who) -> Result<(), Refusal> {
    if !ambient_on {
        return Err(Refusal::AmbientOff);
    }
    if !who.capability {
        return Err(Refusal::NoCapability);
    }
    if who.agent && !who.autonomy_full {
        return Err(Refusal::AgentNeedsFull);
    }
    if !who.human_recent && !who.ambient_grant {
        return Err(Refusal::NeedsAmbientGrant);
    }
    Ok(())
}

/// The persisted switch, exactly one of two texts.
#[must_use]
pub fn conf_text(on: bool) -> &'static str {
    if on {
        "ambient on\n"
    } else {
        "ambient off\n"
    }
}

/// `Some(state)` only for exactly what `conf_text` writes; anything else
/// (torn write, hand edit) falls back to the build default.
#[must_use]
pub fn parse_conf(b: &[u8]) -> Option<bool> {
    if b == conf_text(true).as_bytes() {
        Some(true)
    } else if b == conf_text(false).as_bytes() {
        Some(false)
    } else {
        None
    }
}

/// Who a push-to-talk press belongs to (security review 2026-12-02: the
/// proof was a global timestamp any script could ride).  A press is a
/// one-time token: recorded only for real local input, bound to its owner,
/// consumed by the capture it opens.
pub const OWNER_NONE: u32 = 0;
/// A line typed at the local console (not SSH, not a script line, not an
/// agent line).
pub const OWNER_CONSOLE: u32 = u32::MAX;
/// The console's own Python (`sandbox::DEFAULT_SCRIPT_ID`).
pub const CONSOLE_SCRIPT: u32 = 1;

/// Whether a press owned by `owner` may open the microphone for a caller
/// running as sandbox script `caller` (0 = none).
#[must_use]
pub fn token_matches(owner: u32, caller: u32) -> bool {
    match owner {
        OWNER_NONE => false,
        OWNER_CONSOLE => caller == 0 || caller == CONSOLE_SCRIPT,
        app => app == caller,
    }
}
