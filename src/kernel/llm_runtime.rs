use alloc::string::String;
use core::fmt::Write;
use core::str;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};

use spin::Mutex;

use crate::kernel::fs;
use crate::kernel::llm_engine;

/// Default local-LLM memory budget.  Raised 256 MiB -> 4 GiB (2026-08-23):
/// the default board pack is now Qwen2.5-1.5B (~1.07 GiB) and residency
/// requires pack <= budget/2 (`effective_window_bytes` half-budget rule),
/// so 2 GiB still paged (board-measured 0.14 tok/s at a 256 KiB window;
/// `resident_kb=256` in llm status).  4 GiB/2 = 2 GiB clears the qwen pack
/// and the 3B-class alt packs with KV + workspace headroom on the 8 GiB
/// board (the budget is an admission ceiling, not an allocation).  This is an admission
/// ceiling, not an allocation; small-RAM targets lower it via
/// `llm budget <mb>`.
///
/// Build-time override `NEXUSAI_LLM_BUDGET_MB` (2026-11-08): the `MoE` images
/// bake 4400 so the 2158 MiB Q2S pack clears the budget/2 residency rule
/// (2 × 2158 = 4316) with dense primary + planner still resident.
pub const DEFAULT_MEMORY_BUDGET_BYTES: u64 = default_memory_budget_bytes();

/// const-friendly decimal parse of `NEXUSAI_LLM_BUDGET_MB`; garbage or
/// absent → the 4 GiB default, never a build failure.
const fn default_memory_budget_bytes() -> u64 {
    match option_env!("NEXUSAI_LLM_BUDGET_MB") {
        Some(s) => {
            let b = s.as_bytes();
            if b.is_empty() || b.len() > 5 {
                return 4096 * 1024 * 1024;
            }
            let mut v = 0u64;
            let mut i = 0;
            while i < b.len() {
                if !b[i].is_ascii_digit() {
                    return 4096 * 1024 * 1024;
                }
                v = v * 10 + (b[i] - b'0') as u64;
                i += 1;
            }
            v << 20
        }
        None => 4096 * 1024 * 1024,
    }
}
pub const DEFAULT_KV_CACHE_BUDGET_BYTES: u64 = 32 * 1024 * 1024;
pub const DEFAULT_PROMPT_CACHE_ENTRIES: u32 = 16;
pub const DEFAULT_CONTEXT_TOKENS: u32 = 1024;
pub const CONFIG_DIR: &str = "/etc/agentic";
pub const CONFIG_PATH: &str = "/etc/agentic/llm.conf";
pub const MODEL_REGISTRY_PATH: &str = "/etc/agentic/llm-models.conf";
/// Retired: `/etc/agentic/llm-autoboot` sentinel. Autoboot used to require
/// this marker file in EFS2 in addition to the staged model blob; the gate
/// was dropped 2026-09-21 so a present, valid model blob is sufficient and
/// models are ready right away at boot without a second artifact.
/// Default autoboot model location. The TinyLlama-1.1B-Chat pack is too
/// large for the on-OS filesystem (16 MB cap), so it ships as a raw blob at
/// LBA 65535 of the primary virtio-blk device. Earlier builds used
/// `/models/tinystories20m/manifest.nxllm`; that FS-backed path is still
/// accepted by `load_manifest_path` for legacy images.
// Keep the runtime autoboot registry and the board image writer on the exact
// same compile-time LBA.  The old hard-coded 65535 value is the QEMU default;
// Orange Pi images stage Qwen at NEXUSAI_LLM_DISK_BLOB_LBA (normally 262144),
// so using 65535 made zero-setup boot read unrelated sectors and report
// `pack-invalid`.
pub const AUTOBOOT_MODEL_PATH: &str = llm_engine::BOARD_DISK_BLOB_PATH;
// Slots 0..=4 (2026-12-17): 0 dense primary, 1 planner, 2/3/4 the OLMoE
// Q2S/Q3S/Q4 packs of the full 5B / 5 Plus cards.  Slot 4 was added by the
// image recipe on 2026-11-11 but this cap stayed at 4, so every full card
// carrying the Q4 pack printed "moe slot seed failed (extra slot)" at boot
// and `llm model select 4` was refused: 4.3 GB staged, unreachable (5 Plus
// board 2026-12-17).  main.rs asserts the cap covers slot 4.
// Slot 5 (2026-12-19): the Qwen3-4B pack of the Orange Pi 5 Plus full card.
// Slot 6 (2026-12-23): the BitNet 2B ternary pack of the same card.
pub const MAX_MODEL_SLOTS: usize = 7;

const MAX_MODEL_PATH_BYTES: usize = 160;
const CONFIG_READ_MAX: usize = 512;
// Holds a registry of MAX_MODEL_SLOTS entries at the longest path
// (7 x ~181 B + header lines); 768 only fit four, and a file that outgrows
// the buffer fails to load (BufferTooSmall) rather than truncating.
const REGISTRY_READ_MAX: usize = 1536;
const UNSELECTED_SLOT: u8 = u8::MAX;

const FEATURE_AVAILABLE: bool = cfg!(feature = "llm-runtime");

#[repr(u8)]
#[derive(Copy, Clone, PartialEq, Eq)]
pub enum RuntimeMode {
    Off = 0,
    Shadow = 1,
    Interactive = 2,
}

impl RuntimeMode {
    fn from_raw(value: u8) -> Self {
        match value {
            1 => Self::Shadow,
            2 => Self::Interactive,
            _ => Self::Off,
        }
    }
}

#[repr(u8)]
#[derive(Copy, Clone, PartialEq, Eq)]
pub enum ModelProfile {
    Tiny = 0,
    Small = 1,
    Custom = 2,
}

impl ModelProfile {
    fn from_raw(value: u8) -> Self {
        match value {
            0 => Self::Tiny,
            2 => Self::Custom,
            _ => Self::Small,
        }
    }
}

/// Console-chat routing priority between local on-device inference and the
/// remote LLM (Azure / `OpenAI`).  Set via `llm priority <mode>` from the CLI;
/// persisted in `/etc/agentic/llm.conf` as `priority=<label>`.
///
/// The default is `RemoteFirst`: try remote, fall back to local if the
/// remote call fails or returns empty.  Operators on slow networks or
/// HIPAA-strict deployments typically want `LocalFirst` or `LocalOnly`.
#[repr(u8)]
#[derive(Copy, Clone, PartialEq, Eq)]
pub enum Priority {
    RemoteFirst = 0,
    LocalFirst = 1,
    RemoteOnly = 2,
    LocalOnly = 3,
}

impl Priority {
    pub fn from_raw(value: u8) -> Self {
        match value {
            1 => Self::LocalFirst,
            2 => Self::RemoteOnly,
            3 => Self::LocalOnly,
            _ => Self::RemoteFirst,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::RemoteFirst => "remote-first",
            Self::LocalFirst => "local-first",
            Self::RemoteOnly => "remote-only",
            Self::LocalOnly => "local-only",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "remote-first" | "remote_first" => Some(Self::RemoteFirst),
            "local-first" | "local_first" => Some(Self::LocalFirst),
            "remote-only" | "remote_only" => Some(Self::RemoteOnly),
            "local-only" | "local_only" => Some(Self::LocalOnly),
            _ => None,
        }
    }

    /// True when remote should be attempted as part of the chat dispatch.
    pub fn allows_remote(self) -> bool {
        matches!(
            self,
            Self::RemoteFirst | Self::LocalFirst | Self::RemoteOnly
        )
    }

    /// True when local should be attempted as part of the chat dispatch.
    pub fn allows_local(self) -> bool {
        matches!(self, Self::RemoteFirst | Self::LocalFirst | Self::LocalOnly)
    }

    /// True when remote should be tried BEFORE local.
    pub fn remote_first(self) -> bool {
        matches!(self, Self::RemoteFirst | Self::RemoteOnly)
    }
}

#[derive(Copy, Clone)]
pub struct ModelRegistryEntry {
    pub slot: u8,
    pub active: bool,
    pub profile: ModelProfile,
    pub context_tokens: u32,
    pub path_len: usize,
    pub path: [u8; MAX_MODEL_PATH_BYTES],
}

impl ModelRegistryEntry {
    pub const fn empty() -> Self {
        Self {
            slot: 0,
            active: false,
            profile: ModelProfile::Small,
            context_tokens: DEFAULT_CONTEXT_TOKENS,
            path_len: 0,
            path: [0; MAX_MODEL_PATH_BYTES],
        }
    }

    pub fn path_str(&self) -> Option<&str> {
        if !self.active || self.path_len == 0 {
            return None;
        }

        str::from_utf8(&self.path[..self.path_len]).ok()
    }
}

#[derive(Copy, Clone)]
pub struct LlmRuntimeStatus {
    pub available: bool,
    pub initialized: bool,
    pub enabled: bool,
    pub mode: RuntimeMode,
    pub profile: ModelProfile,
    pub priority: Priority,
    pub memory_budget_bytes: u64,
    pub kv_cache_budget_bytes: u64,
    pub prompt_cache_entries: u32,
    pub max_context_tokens: u32,
    pub registered_models: u32,
    pub selected_model_slot: Option<u32>,
    pub service_loops: u64,
    pub idle_loops: u64,
    pub last_tick: u64,
}

struct ModelRegistry {
    /// All access to the entry table goes through this mutex. Wrapping the
    /// array (rather than handing out raw `&mut` via `UnsafeCell`) prevents
    /// two FFI callers from observing overlapping `&mut` references — which
    /// is undefined behaviour in Rust even on bare metal.
    entries: Mutex<[ModelRegistryEntry; MAX_MODEL_SLOTS]>,
    selected_slot: AtomicU8,
    /// Registry slot of the PLANNER model (planner-slot spec 2026-08-23):
    /// the small model the console plan glue swaps in to author plans.
    /// Distinct from the agent-readiness concept `planner_ready()`.
    /// Persisted as `planner_model=<n>`; when the persisted registry has
    /// NO `planner_model=` line at all (fresh device, operator never
    /// touched the setting), the board seed block auto-selects the staged
    /// 0.5B planner blob VOLATILELY (2026-09-26 — the manual `llm planner
    /// select 1` step is obsolete on planner-bearing images).  An explicit
    /// operator choice — including `llm planner select none` — writes the
    /// key and is never overridden by the seed.
    planner_model_slot: AtomicU8,
    /// True when the last `load_model_registry` parse SAW a
    /// `planner_model=` line (any value, valid or not).  Distinguishes
    /// "never configured" (auto-select allowed) from "explicitly set or
    /// cleared" (operator choice, leave alone).
    planner_slot_configured: AtomicBool,
}

impl ModelRegistry {
    const fn new() -> Self {
        Self {
            entries: Mutex::new([ModelRegistryEntry::empty(); MAX_MODEL_SLOTS]),
            selected_slot: AtomicU8::new(UNSELECTED_SLOT),
            planner_model_slot: AtomicU8::new(UNSELECTED_SLOT),
            planner_slot_configured: AtomicBool::new(false),
        }
    }

    /// Acquire the registry mutex and hand mutable access to `f`.
    ///
    /// The closure must not call back into `with_mut` or `with_ref` on the
    /// same registry — doing so would deadlock on the spin mutex.
    fn with_mut<R>(&self, f: impl FnOnce(&mut [ModelRegistryEntry; MAX_MODEL_SLOTS]) -> R) -> R {
        let mut guard = self.entries.lock();
        f(&mut guard)
    }

    /// Acquire the registry mutex and hand shared access to `f`.
    ///
    /// Same re-entrancy caveat as `with_mut`.
    fn with_ref<R>(&self, f: impl FnOnce(&[ModelRegistryEntry; MAX_MODEL_SLOTS]) -> R) -> R {
        let guard = self.entries.lock();
        f(&guard)
    }
}

static INITIALIZED: AtomicBool = AtomicBool::new(false);
static ENABLED: AtomicBool = AtomicBool::new(false);
static MODE: AtomicU8 = AtomicU8::new(RuntimeMode::Off as u8);
static PROFILE: AtomicU8 = AtomicU8::new(ModelProfile::Small as u8);
static PRIORITY: AtomicU8 = AtomicU8::new(Priority::RemoteFirst as u8);
/// Operator quantisation preference for the local NPU matvec routes,
/// persisted in llm.conf as `quant=<label>`.  Resolved to a concrete
/// int4/int8 route by `llm_engine` when a model loads (`Auto` picks per
/// model family).
static QUANT_PREF: AtomicU8 = AtomicU8::new(QuantPref::Int8 as u8);
static MEMORY_BUDGET_BYTES: AtomicU64 = AtomicU64::new(DEFAULT_MEMORY_BUDGET_BYTES);
static KV_CACHE_BUDGET_BYTES: AtomicU64 = AtomicU64::new(DEFAULT_KV_CACHE_BUDGET_BYTES);
static PROMPT_CACHE_ENTRIES: AtomicU32 = AtomicU32::new(DEFAULT_PROMPT_CACHE_ENTRIES);
static MAX_CONTEXT_TOKENS: AtomicU32 = AtomicU32::new(DEFAULT_CONTEXT_TOKENS);
static SERVICE_LOOPS: AtomicU64 = AtomicU64::new(0);
static IDLE_LOOPS: AtomicU64 = AtomicU64::new(0);
static LAST_TICK: AtomicU64 = AtomicU64::new(0);
static MODEL_REGISTRY: ModelRegistry = ModelRegistry::new();

/// Serialises compound mutations of the runtime configuration (the bag of
/// `ENABLED`/`MODE`/`PROFILE`/`MAX_CONTEXT_TOKENS`/budget atomics plus the
/// model registry that `ensure_autoboot_ready` updates as a single unit).
///
/// Without this, a concurrent caller of `set_mode(Off)` between two atomic
/// stores in `ensure_autoboot_ready` can leave the runtime in a half-applied
/// state (e.g. ENABLED=true but MODE=Off, or MODE=Interactive but no model
/// selected). Trivial readers (`is_enabled`, `status`, `max_context_tokens`)
/// don't need the lock — they tolerate stale snapshots.
static RUNTIME_CONFIG_LOCK: Mutex<()> = Mutex::new(());

/// Which quantisation the local inference matvec routes should use.
/// `Int4` maps to the FFN-selective W4A4 mode (attention + classifier stay
/// int8 — the accuracy-sim-backed configuration), never the degraded
/// `full` route.  `Auto` defers the choice to the loaded model family.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum QuantPref {
    Int8 = 0,
    Int4 = 1,
    Auto = 2,
}

impl QuantPref {
    pub fn from_raw(value: u8) -> Self {
        match value {
            1 => Self::Int4,
            2 => Self::Auto,
            _ => Self::Int8,
        }
    }
}

pub fn quant_pref_label(pref: QuantPref) -> &'static str {
    match pref {
        QuantPref::Int8 => "int8",
        QuantPref::Int4 => "int4",
        QuantPref::Auto => "auto",
    }
}

pub fn parse_quant_pref(value: &str) -> Option<QuantPref> {
    match value.trim() {
        "int8" => Some(QuantPref::Int8),
        "int4" => Some(QuantPref::Int4),
        "auto" => Some(QuantPref::Auto),
        _ => None,
    }
}

fn mode_label(mode: RuntimeMode) -> &'static str {
    match mode {
        RuntimeMode::Off => "off",
        RuntimeMode::Shadow => "shadow",
        RuntimeMode::Interactive => "interactive",
    }
}

fn parse_mode(value: &str) -> Option<RuntimeMode> {
    match value.trim() {
        "off" => Some(RuntimeMode::Off),
        "shadow" => Some(RuntimeMode::Shadow),
        "interactive" => Some(RuntimeMode::Interactive),
        _ => None,
    }
}

fn profile_label(profile: ModelProfile) -> &'static str {
    match profile {
        ModelProfile::Tiny => "tiny",
        ModelProfile::Small => "small",
        ModelProfile::Custom => "custom",
    }
}

fn parse_profile(value: &str) -> Option<ModelProfile> {
    match value.trim() {
        "tiny" => Some(ModelProfile::Tiny),
        "small" => Some(ModelProfile::Small),
        "custom" => Some(ModelProfile::Custom),
        _ => None,
    }
}

fn ensure_storage_paths() -> bool {
    if fs::create_dir_path(CONFIG_DIR).is_err() {
        return false;
    }

    if fs::resolve_path(CONFIG_PATH).ok().flatten().is_none()
        && fs::create_file_path(CONFIG_PATH, b"").is_err()
    {
        return false;
    }

    if fs::resolve_path(MODEL_REGISTRY_PATH)
        .ok()
        .flatten()
        .is_none()
        && fs::create_file_path(MODEL_REGISTRY_PATH, b"").is_err()
    {
        return false;
    }

    true
}

fn path_exists(path: &str) -> bool {
    // Disk-blob model paths ("disk-blob:<lba>") refer to a raw region on the
    // primary virtio-blk device, not a filesystem entry. Treat them as
    // present so autoboot/loaders proceed; the engine validates the on-disk
    // header before allocating.
    if path.starts_with(llm_engine::DISK_BLOB_PATH_PREFIX) {
        return llm_engine::parse_disk_blob_lba(path).is_some();
    }
    // Task 18: `gguf-blob:<lba>` is the same idea as `disk-blob:<lba>` but
    // points at a raw GGUF file rather than an NXLLMPK1 pack. The actual disk
    // reader + weight-assembly path lands in a Task 17 follow-up; for now we
    // accept the URI form so the registry round-trip works.
    #[cfg(feature = "llm-gguf-direct")]
    {
        if path.starts_with(llm_engine::GGUF_BLOB_PATH_PREFIX) {
            return llm_engine::parse_gguf_blob_lba(path).is_some();
        }
    }
    fs::resolve_path(path).ok().flatten().is_some()
}

pub fn save_config() -> bool {
    if !FEATURE_AVAILABLE || !INITIALIZED.load(Ordering::Acquire) || !ensure_storage_paths() {
        return false;
    }

    let mut body = String::with_capacity(128);
    let _ = write!(
        &mut body,
        "enabled={}\nmode={}\nprofile={}\npriority={}\nquant={}\nmemory_budget_mb={}\nkv_cache_budget_mb={}\nprompt_cache_entries={}\ncontext_tokens={}\n",
        i32::from(ENABLED.load(Ordering::Acquire)),
        mode_label(RuntimeMode::from_raw(MODE.load(Ordering::Acquire))),
        profile_label(ModelProfile::from_raw(PROFILE.load(Ordering::Acquire))),
        Priority::from_raw(PRIORITY.load(Ordering::Acquire)).label(),
        quant_pref_label(QuantPref::from_raw(QUANT_PREF.load(Ordering::Acquire))),
        MEMORY_BUDGET_BYTES.load(Ordering::Acquire) / (1024 * 1024),
        KV_CACHE_BUDGET_BYTES.load(Ordering::Acquire) / (1024 * 1024),
        PROMPT_CACHE_ENTRIES.load(Ordering::Acquire),
        MAX_CONTEXT_TOKENS.load(Ordering::Acquire),
    );

    fs::upsert_file_path(CONFIG_PATH, body.as_bytes()).is_ok()
}

pub fn load_config(now_ticks: u64) -> bool {
    if !FEATURE_AVAILABLE || !INITIALIZED.load(Ordering::Acquire) || !ensure_storage_paths() {
        return false;
    }

    let mut buf = [0u8; CONFIG_READ_MAX];
    let Ok(len) = fs::read_file_path(CONFIG_PATH, &mut buf) else {
        return false;
    };
    let Ok(raw) = str::from_utf8(&buf[..len]) else {
        return false;
    };

    let mut enabled = false;
    let mut mode = RuntimeMode::Off;
    let mut profile = ModelProfile::Small;
    let mut priority = Priority::RemoteFirst;
    let mut quant = QuantPref::Int8;
    let mut mem_mb = (DEFAULT_MEMORY_BUDGET_BYTES / (1024 * 1024)) as u32;
    let mut kv_mb = (DEFAULT_KV_CACHE_BUDGET_BYTES / (1024 * 1024)) as u32;
    let mut prompt_entries = DEFAULT_PROMPT_CACHE_ENTRIES;
    let mut context_tokens = DEFAULT_CONTEXT_TOKENS;

    for line in raw.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }

        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let value = value.trim();

        match key {
            "enabled" => enabled = value == "1" || value.eq_ignore_ascii_case("true"),
            "mode" => {
                if let Some(parsed) = parse_mode(value) {
                    mode = parsed;
                }
            }
            "profile" => {
                if let Some(parsed) = parse_profile(value) {
                    profile = parsed;
                }
            }
            "priority" => {
                if let Some(parsed) = Priority::parse(value) {
                    priority = parsed;
                }
            }
            "quant" => {
                if let Some(parsed) = parse_quant_pref(value) {
                    quant = parsed;
                }
            }
            "memory_budget_mb" => {
                if let Ok(parsed) = value.parse::<u32>() {
                    mem_mb = parsed.max(16);
                }
            }
            "kv_cache_budget_mb" => {
                if let Ok(parsed) = value.parse::<u32>() {
                    kv_mb = parsed.max(4);
                }
            }
            "prompt_cache_entries" => {
                if let Ok(parsed) = value.parse::<u32>() {
                    prompt_entries = parsed.max(1);
                }
            }
            "context_tokens" => {
                if let Ok(parsed) = value.parse::<u32>() {
                    context_tokens = parsed.max(128);
                }
            }
            _ => {}
        }
    }

    let mem_bytes = u64::from(mem_mb) * 1024 * 1024;
    let kv_bytes = core::cmp::min(u64::from(kv_mb) * 1024 * 1024, mem_bytes);
    let resolved_mode = if enabled {
        if mode == RuntimeMode::Off {
            RuntimeMode::Shadow
        } else {
            mode
        }
    } else {
        RuntimeMode::Off
    };

    let _config_guard = RUNTIME_CONFIG_LOCK.lock();
    LAST_TICK.store(now_ticks, Ordering::Release);
    ENABLED.store(enabled, Ordering::Release);
    MODE.store(resolved_mode as u8, Ordering::Release);
    PROFILE.store(profile as u8, Ordering::Release);
    PRIORITY.store(priority as u8, Ordering::Release);
    QUANT_PREF.store(quant as u8, Ordering::Release);
    MEMORY_BUDGET_BYTES.store(mem_bytes, Ordering::Release);
    KV_CACHE_BUDGET_BYTES.store(kv_bytes, Ordering::Release);
    PROMPT_CACHE_ENTRIES.store(prompt_entries, Ordering::Release);
    MAX_CONTEXT_TOKENS.store(context_tokens, Ordering::Release);
    true
}

/// Current console-chat routing priority (default `RemoteFirst`).
pub fn priority() -> Priority {
    Priority::from_raw(PRIORITY.load(Ordering::Acquire))
}

/// Current operator quantisation preference (default `Int8`).
pub fn quant_pref() -> QuantPref {
    QuantPref::from_raw(QUANT_PREF.load(Ordering::Acquire))
}

/// Update the quantisation preference and persist it to llm.conf.  The
/// caller is responsible for applying the resolved int4/int8 route to the
/// live engine (`llm_engine::apply_quant_pref`).
pub fn set_quant_pref(pref: QuantPref, now_ticks: u64) -> bool {
    QUANT_PREF.store(pref as u8, Ordering::Release);
    LAST_TICK.store(now_ticks, Ordering::Release);
    save_config();
    true
}

/// Update the console-chat routing priority and persist to llm.conf.
/// Returns false if the runtime is not yet initialised.
pub fn set_priority(new_priority: Priority, now_ticks: u64) -> bool {
    if !set_priority_in_memory(new_priority, now_ticks) {
        return false;
    }
    save_config();
    true
}

/// In-memory-only priority update. The atomic flip takes effect immediately
/// (LLM routing reads PRIORITY on every chat dispatch), but the persistent
/// `nexusai.conf` write is skipped — call `save_config()` afterwards to
/// persist. Splitting these two lets the CLI print user-visible feedback
/// before the virtio-blk write completes, so `set local llm` feels instant
/// instead of waiting ~hundreds of ms for the FS write.
pub fn set_priority_in_memory(new_priority: Priority, now_ticks: u64) -> bool {
    if !FEATURE_AVAILABLE || !INITIALIZED.load(Ordering::Acquire) {
        return false;
    }
    let _config_guard = RUNTIME_CONFIG_LOCK.lock();
    PRIORITY.store(new_priority as u8, Ordering::Release);
    LAST_TICK.store(now_ticks, Ordering::Release);
    true
}

pub fn save_model_registry() -> bool {
    if !FEATURE_AVAILABLE || !INITIALIZED.load(Ordering::Acquire) || !ensure_storage_paths() {
        return false;
    }

    let mut body = String::with_capacity(32 + MAX_MODEL_SLOTS * 48);
    let selected = MODEL_REGISTRY.selected_slot.load(Ordering::Acquire);
    if selected == UNSELECTED_SLOT {
        body.push_str("selected=none\n");
    } else {
        let _ = writeln!(&mut body, "selected={selected}");
    }
    let planner = MODEL_REGISTRY.planner_model_slot.load(Ordering::Acquire);
    // Write a `planner_model=` line ONLY for an explicitly configured
    // choice (set or clear via `llm planner select`, which raises
    // planner_slot_configured before calling this).  An unconditional
    // `planner_model=none` here was parsed back on the next boot as an
    // explicit `llm planner select none` — ANY planner_model= line marks
    // the slot configured — which permanently blocked the zero-step
    // auto-select on boards that had merely saved the registry before
    // ever picking a planner (board 2026-10-21: `llm planner open` ->
    // no-selected-model with a perfectly good active slot 1).  A volatile
    // boot-seed selection deliberately leaves no line: the next boot
    // re-derives it from blob presence, and an operator's explicit choice
    // still wins (see set_planner_model_slot_volatile).
    if MODEL_REGISTRY
        .planner_slot_configured
        .load(Ordering::Acquire)
    {
        if planner == UNSELECTED_SLOT {
            body.push_str("planner_model=none\n");
        } else {
            let _ = writeln!(&mut body, "planner_model={planner}");
        }
    }

    MODEL_REGISTRY.with_ref(|entries| {
        for entry in entries {
            if !entry.active {
                continue;
            }

            let path = entry.path_str().unwrap_or("");
            let _ = writeln!(
                &mut body,
                "{}|{}|{}|{}",
                entry.slot,
                profile_label(entry.profile),
                entry.context_tokens,
                path,
            );
        }
    });

    fs::upsert_file_path(MODEL_REGISTRY_PATH, body.as_bytes()).is_ok()
}

pub fn load_model_registry(now_ticks: u64) -> bool {
    if !FEATURE_AVAILABLE || !INITIALIZED.load(Ordering::Acquire) || !ensure_storage_paths() {
        return false;
    }

    let mut buf = [0u8; REGISTRY_READ_MAX];
    let Ok(len) = fs::read_file_path(MODEL_REGISTRY_PATH, &mut buf) else {
        return false;
    };
    let Ok(raw) = str::from_utf8(&buf[..len]) else {
        return false;
    };

    let mut parsed_entries = [ModelRegistryEntry::empty(); MAX_MODEL_SLOTS];
    let mut selected_slot = UNSELECTED_SLOT;
    let mut planner_slot = UNSELECTED_SLOT;
    let mut planner_configured = false;

    for line in raw.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }

        if let Some(value) = line.strip_prefix("selected=") {
            let value = value.trim();
            if value.eq_ignore_ascii_case("none") {
                selected_slot = UNSELECTED_SLOT;
            } else if let Ok(slot) = value.parse::<usize>() {
                if slot < MAX_MODEL_SLOTS {
                    selected_slot = slot as u8;
                }
            }
            continue;
        }

        if let Some(value) = line.strip_prefix("planner_model=") {
            planner_configured = true;
            let value = value.trim();
            if value.eq_ignore_ascii_case("none") {
                planner_slot = UNSELECTED_SLOT;
            } else if let Ok(slot) = value.parse::<usize>() {
                if slot < MAX_MODEL_SLOTS {
                    planner_slot = slot as u8;
                }
            }
            continue;
        }

        let mut parts = line.splitn(4, '|');
        let Some(slot_raw) = parts.next() else {
            continue;
        };
        let Some(profile_raw) = parts.next() else {
            continue;
        };
        let Some(context_raw) = parts.next() else {
            continue;
        };
        let Some(path_raw) = parts.next() else {
            continue;
        };

        let Ok(slot) = slot_raw.parse::<usize>() else {
            continue;
        };
        let Some(profile) = parse_profile(profile_raw) else {
            continue;
        };
        let Ok(context_tokens) = context_raw.parse::<u32>() else {
            continue;
        };
        let path = path_raw.trim();
        if slot >= MAX_MODEL_SLOTS || path.is_empty() || path.len() > MAX_MODEL_PATH_BYTES {
            continue;
        }

        let mut entry = ModelRegistryEntry::empty();
        entry.slot = slot as u8;
        entry.active = true;
        entry.profile = profile;
        entry.context_tokens = context_tokens.max(128);
        entry.path_len = path.len();
        entry.path[..entry.path_len].copy_from_slice(path.as_bytes());
        parsed_entries[slot] = entry;
    }

    if selected_slot != UNSELECTED_SLOT && !parsed_entries[selected_slot as usize].active {
        selected_slot = UNSELECTED_SLOT;
    }
    if planner_slot != UNSELECTED_SLOT && !parsed_entries[planner_slot as usize].active {
        planner_slot = UNSELECTED_SLOT;
    }

    MODEL_REGISTRY.with_mut(|entries| *entries = parsed_entries);
    MODEL_REGISTRY
        .selected_slot
        .store(selected_slot, Ordering::Release);
    MODEL_REGISTRY
        .planner_model_slot
        .store(planner_slot, Ordering::Release);
    MODEL_REGISTRY
        .planner_slot_configured
        .store(planner_configured, Ordering::Release);
    LAST_TICK.store(now_ticks, Ordering::Release);
    true
}

pub fn init_persistent_state(now_ticks: u64) -> bool {
    let config_exists = fs::resolve_path(CONFIG_PATH).ok().flatten().is_some();
    let registry_exists = fs::resolve_path(MODEL_REGISTRY_PATH)
        .ok()
        .flatten()
        .is_some();

    if !FEATURE_AVAILABLE || !INITIALIZED.load(Ordering::Acquire) || !ensure_storage_paths() {
        return false;
    }

    let config_ok = if config_exists {
        load_config(now_ticks)
    } else {
        save_config()
    };
    let registry_ok = if registry_exists {
        load_model_registry(now_ticks)
    } else {
        save_model_registry()
    };
    config_ok && registry_ok
}

pub fn list_models(out: &mut [ModelRegistryEntry]) -> usize {
    let mut written = 0usize;
    MODEL_REGISTRY.with_ref(|entries| {
        for entry in entries {
            if !entry.active || written >= out.len() {
                continue;
            }
            out[written] = *entry;
            written += 1;
        }
    });
    written
}

pub fn selected_model_entry() -> Option<ModelRegistryEntry> {
    if !FEATURE_AVAILABLE || !INITIALIZED.load(Ordering::Acquire) {
        return None;
    }

    let selected = MODEL_REGISTRY.selected_slot.load(Ordering::Acquire);
    if selected == UNSELECTED_SLOT || selected as usize >= MAX_MODEL_SLOTS {
        return None;
    }

    MODEL_REGISTRY.with_ref(|entries| {
        let entry = entries[selected as usize];
        if entry.active {
            Some(entry)
        } else {
            None
        }
    })
}

pub fn has_selected_model() -> bool {
    if !FEATURE_AVAILABLE || !INITIALIZED.load(Ordering::Acquire) {
        return false;
    }

    let selected = MODEL_REGISTRY.selected_slot.load(Ordering::Acquire);
    if selected == UNSELECTED_SLOT || selected as usize >= MAX_MODEL_SLOTS {
        return false;
    }

    MODEL_REGISTRY.with_ref(|entries| entries[selected as usize].active)
}

/// Registry slot configured as the planner model (`planner_model=` in the
/// registry file); `None` when unset or the slot is no longer active.
pub fn planner_model_slot() -> Option<usize> {
    if !FEATURE_AVAILABLE || !INITIALIZED.load(Ordering::Acquire) {
        return None;
    }
    let slot = MODEL_REGISTRY.planner_model_slot.load(Ordering::Acquire);
    if slot == UNSELECTED_SLOT || slot as usize >= MAX_MODEL_SLOTS {
        return None;
    }
    MODEL_REGISTRY
        .with_ref(|entries| entries[slot as usize].active)
        .then_some(slot as usize)
}

/// The planner model's registry entry, when configured and active.
pub fn planner_model_entry() -> Option<ModelRegistryEntry> {
    let slot = planner_model_slot()?;
    MODEL_REGISTRY.with_ref(|entries| {
        let entry = entries[slot];
        entry.active.then_some(entry)
    })
}

/// Zero-step planner candidate (2026-10-10, board session 2026-10-09:
/// `llm planner open` failed `no-selected-model` and the operator ran
/// `llm model select 1` — the CHAT selection — trying to fix it).
/// Snapshots the registry and delegates to the pure, host-tested policy
/// in `llm_planner_select`: an active slot that is NOT the chat-selected
/// slot, smallest declared profile first, lowest slot on ties.  Callers
/// must still gate on `!planner_slot_was_configured()` so an explicit
/// `llm planner select none` is never overridden.
pub fn planner_autoselect_candidate() -> Option<usize> {
    if !FEATURE_AVAILABLE || !INITIALIZED.load(Ordering::Acquire) {
        return None;
    }
    let selected = MODEL_REGISTRY.selected_slot.load(Ordering::Acquire);
    let selected = (selected != UNSELECTED_SLOT).then_some(selected as usize);
    MODEL_REGISTRY.with_ref(|entries| {
        let slots: [Option<u8>; MAX_MODEL_SLOTS] =
            core::array::from_fn(|i| entries[i].active.then_some(entries[i].profile as u8));
        crate::kernel::llm_planner_select::autoselect_candidate(&slots, selected)
    })
}

/// Set (or clear with `None`) the planner model slot; persisted
/// immediately.  Rejects inactive slots.
pub fn set_planner_model_slot(slot: Option<usize>, now_ticks: u64) -> bool {
    if !FEATURE_AVAILABLE || !INITIALIZED.load(Ordering::Acquire) {
        return false;
    }
    if !set_planner_model_slot_in_memory(slot) {
        return false;
    }
    // The persisting setter IS the explicit-choice path (2026-10-10):
    // until now `planner_slot_configured` only reflected the boot-time
    // registry parse, so an in-session `llm planner select none` did not
    // raise the flag and a later auto-select (open / plan turn / next
    // in-session check) could have overridden the operator's explicit
    // clear.  Any successful explicit set OR clear marks the slot
    // configured.
    MODEL_REGISTRY
        .planner_slot_configured
        .store(true, Ordering::Release);
    LAST_TICK.store(now_ticks, Ordering::Release);
    save_model_registry()
}

/// In-memory planner-slot update shared by the persisting operator path
/// and the volatile boot seed.
fn set_planner_model_slot_in_memory(slot: Option<usize>) -> bool {
    let raw = match slot {
        None => UNSELECTED_SLOT,
        Some(n) => {
            if n >= MAX_MODEL_SLOTS || !MODEL_REGISTRY.with_ref(|entries| entries[n].active) {
                return false;
            }
            n as u8
        }
    };
    MODEL_REGISTRY
        .planner_model_slot
        .store(raw, Ordering::Release);
    true
}

/// Volatile planner-slot selection for the board boot seed
/// (2026-09-26): auto-selects the staged planner blob WITHOUT writing the
/// registry, so an operator's later explicit `llm planner select`/`none`
/// (which persists the key) always wins over the seed on the next boot.
pub fn set_planner_model_slot_volatile(slot: Option<usize>, now_ticks: u64) -> bool {
    if !FEATURE_AVAILABLE || !INITIALIZED.load(Ordering::Acquire) {
        return false;
    }
    if !set_planner_model_slot_in_memory(slot) {
        return false;
    }
    LAST_TICK.store(now_ticks, Ordering::Release);
    true
}

/// True when the persisted registry contained a `planner_model=` line at
/// last load — i.e. the operator has made an explicit planner choice (set
/// OR cleared) that the boot auto-select must not override.
pub fn planner_slot_was_configured() -> bool {
    if !FEATURE_AVAILABLE || !INITIALIZED.load(Ordering::Acquire) {
        return false;
    }
    MODEL_REGISTRY
        .planner_slot_configured
        .load(Ordering::Acquire)
}

pub fn planner_ready() -> bool {
    FEATURE_AVAILABLE
        && INITIALIZED.load(Ordering::Acquire)
        && ENABLED.load(Ordering::Acquire)
        && RuntimeMode::from_raw(MODE.load(Ordering::Acquire)) != RuntimeMode::Off
        && has_selected_model()
}

pub fn interactive_ready() -> bool {
    FEATURE_AVAILABLE
        && INITIALIZED.load(Ordering::Acquire)
        && ENABLED.load(Ordering::Acquire)
        && RuntimeMode::from_raw(MODE.load(Ordering::Acquire)) == RuntimeMode::Interactive
        && has_selected_model()
}

pub fn max_context_tokens() -> u32 {
    if !FEATURE_AVAILABLE {
        return DEFAULT_CONTEXT_TOKENS;
    }
    MAX_CONTEXT_TOKENS.load(Ordering::Acquire)
}

/// Configured prompt→response cache capacity in entries (2026-10-20: no
/// longer vestigial — the engine syncs it into the live `PromptCache` cap
/// on every inference and from `llm cache entries <n>`).  Persisted as
/// `prompt_cache_entries=` in llm.conf; the serializer already round-trips
/// it (`save_config` writes, `load_config` parses with a floor of 1).
pub fn prompt_cache_entries() -> u32 {
    if !FEATURE_AVAILABLE {
        return DEFAULT_PROMPT_CACHE_ENTRIES;
    }
    PROMPT_CACHE_ENTRIES.load(Ordering::Acquire)
}

/// Update the prompt→response cache capacity.  In-memory only (mirrors
/// `set_context_tokens`): the caller persists with `save_config()`.  The
/// engine's `llm_prompt_cache_set_cap_entries` is the operator-facing path
/// (it resizes the live cache AND lands here); this setter exists for the
/// config-load parity of the other fields.
pub fn set_prompt_cache_entries(entries: u32, now_ticks: u64) -> bool {
    if !FEATURE_AVAILABLE || !INITIALIZED.load(Ordering::Acquire) {
        return false;
    }

    LAST_TICK.store(now_ticks, Ordering::Release);
    PROMPT_CACHE_ENTRIES.store(entries.max(1), Ordering::Release);
    true
}

pub fn memory_budget_bytes() -> u64 {
    if !FEATURE_AVAILABLE {
        return DEFAULT_MEMORY_BUDGET_BYTES;
    }
    MEMORY_BUDGET_BYTES.load(Ordering::Acquire)
}

pub fn register_model(
    slot: usize,
    path: &str,
    profile: ModelProfile,
    context_tokens: u32,
    now_ticks: u64,
) -> bool {
    register_model_internal(slot, path, profile, context_tokens, now_ticks, true)
}

pub fn register_model_volatile(
    slot: usize,
    path: &str,
    profile: ModelProfile,
    context_tokens: u32,
    now_ticks: u64,
) -> bool {
    register_model_internal(slot, path, profile, context_tokens, now_ticks, false)
}

fn register_model_internal(
    slot: usize,
    path: &str,
    profile: ModelProfile,
    context_tokens: u32,
    now_ticks: u64,
    persist: bool,
) -> bool {
    let path_is_valid =
        path.starts_with('/') || path.starts_with(llm_engine::DISK_BLOB_PATH_PREFIX) || {
            #[cfg(feature = "llm-gguf-direct")]
            {
                path.starts_with(llm_engine::GGUF_BLOB_PATH_PREFIX)
            }
            #[cfg(not(feature = "llm-gguf-direct"))]
            {
                false
            }
        };
    if !FEATURE_AVAILABLE
        || !INITIALIZED.load(Ordering::Acquire)
        || slot >= MAX_MODEL_SLOTS
        || !path_is_valid
        || path.is_empty()
        || path.len() > MAX_MODEL_PATH_BYTES
    {
        return false;
    }

    MODEL_REGISTRY.with_mut(|entries| {
        let entry = &mut entries[slot];
        *entry = ModelRegistryEntry::empty();
        entry.slot = slot as u8;
        entry.active = true;
        entry.profile = profile;
        entry.context_tokens = context_tokens.max(128);
        entry.path_len = path.len();
        entry.path[..entry.path_len].copy_from_slice(path.as_bytes());
    });

    if MODEL_REGISTRY.selected_slot.load(Ordering::Acquire) == UNSELECTED_SLOT {
        MODEL_REGISTRY
            .selected_slot
            .store(slot as u8, Ordering::Release);
    }

    LAST_TICK.store(now_ticks, Ordering::Release);
    if persist {
        save_model_registry()
    } else {
        true
    }
}

pub fn select_model(slot: usize, now_ticks: u64) -> bool {
    select_model_internal(slot, now_ticks, true)
}

pub fn select_model_volatile(slot: usize, now_ticks: u64) -> bool {
    select_model_internal(slot, now_ticks, false)
}

fn select_model_internal(slot: usize, now_ticks: u64, persist: bool) -> bool {
    if !FEATURE_AVAILABLE || !INITIALIZED.load(Ordering::Acquire) || slot >= MAX_MODEL_SLOTS {
        return false;
    }

    let mut active = false;
    MODEL_REGISTRY.with_ref(|entries| {
        active = entries[slot].active;
    });
    if !active {
        return false;
    }

    MODEL_REGISTRY
        .selected_slot
        .store(slot as u8, Ordering::Release);
    LAST_TICK.store(now_ticks, Ordering::Release);
    if persist {
        save_model_registry()
    } else {
        true
    }
}

pub fn ensure_autoboot_ready(now_ticks: u64) -> bool {
    if !FEATURE_AVAILABLE || !INITIALIZED.load(Ordering::Acquire) {
        return false;
    }

    // No sentinel file required: a valid staged blob at the compile-time
    // board LBA is enough (header-magic probe, one sector read). Images
    // without a staged pack skip autoboot silently.
    if !llm_engine::disk_blob_present(AUTOBOOT_MODEL_PATH) {
        return false;
    }

    // Hold the runtime config lock for the entire compound update so a
    // concurrent set_mode/set_profile/etc. cannot interleave between our
    // ENABLED/MODE/PROFILE/MAX_CONTEXT_TOKENS stores below.
    let _config_guard = RUNTIME_CONFIG_LOCK.lock();

    let selected_ready =
        selected_model_entry().is_some_and(|entry| entry.path_str().is_some_and(path_exists));

    let mut changed = false;

    if !selected_ready {
        let mut packaged_slot: Option<usize> = None;
        let mut free_slot: Option<usize> = None;

        MODEL_REGISTRY.with_ref(|entries| {
            for (index, entry) in entries.iter().enumerate() {
                if !entry.active {
                    if free_slot.is_none() {
                        free_slot = Some(index);
                    }
                    continue;
                }

                if let Some(path) = entry.path_str() {
                    if path == AUTOBOOT_MODEL_PATH {
                        packaged_slot = Some(index);
                        break;
                    }
                }
            }
        });

        let target_slot = packaged_slot.or(free_slot).unwrap_or(0);
        if packaged_slot.is_none()
            && !register_model(
                target_slot,
                AUTOBOOT_MODEL_PATH,
                ModelProfile::Small,
                DEFAULT_CONTEXT_TOKENS,
                now_ticks,
            )
        {
            return false;
        }

        if MODEL_REGISTRY.selected_slot.load(Ordering::Acquire) != target_slot as u8 {
            if !select_model(target_slot, now_ticks) {
                return false;
            }
            changed = true;
        } else if packaged_slot.is_none() {
            changed = true;
        }
    }

    if RuntimeMode::from_raw(MODE.load(Ordering::Acquire)) != RuntimeMode::Interactive
        || !ENABLED.load(Ordering::Acquire)
    {
        LAST_TICK.store(now_ticks, Ordering::Release);
        ENABLED.store(true, Ordering::Release);
        MODE.store(RuntimeMode::Interactive as u8, Ordering::Release);
        changed = true;
    }

    if PROFILE.load(Ordering::Acquire) != ModelProfile::Small as u8 {
        LAST_TICK.store(now_ticks, Ordering::Release);
        PROFILE.store(ModelProfile::Small as u8, Ordering::Release);
        changed = true;
    }

    // INT8 is the supported production route for the bundled Qwen 2.5 board
    // image.  Repair an older persisted `int4`/`auto` preference during the
    // same atomic autoboot transaction so a stale config cannot reactivate an
    // experimental route after a reboot.
    if quant_pref() != QuantPref::Int8 {
        QUANT_PREF.store(QuantPref::Int8 as u8, Ordering::Release);
        LAST_TICK.store(now_ticks, Ordering::Release);
        changed = true;
    }

    if MAX_CONTEXT_TOKENS.load(Ordering::Acquire) < DEFAULT_CONTEXT_TOKENS {
        LAST_TICK.store(now_ticks, Ordering::Release);
        MAX_CONTEXT_TOKENS.store(DEFAULT_CONTEXT_TOKENS, Ordering::Release);
        changed = true;
    }

    if changed {
        let _ = save_model_registry();
        let _ = save_config();
    }

    selected_model_entry().is_some_and(|entry| entry.path_str().is_some_and(path_exists))
        && ENABLED.load(Ordering::Acquire)
        && RuntimeMode::from_raw(MODE.load(Ordering::Acquire)) == RuntimeMode::Interactive
}

pub fn should_eager_load_selected_model() -> bool {
    if !FEATURE_AVAILABLE || !INITIALIZED.load(Ordering::Acquire) {
        return false;
    }

    if !ENABLED.load(Ordering::Acquire)
        || RuntimeMode::from_raw(MODE.load(Ordering::Acquire)) != RuntimeMode::Interactive
    {
        return false;
    }

    let Some(entry) = selected_model_entry() else {
        return false;
    };
    let Some(path) = entry.path_str() else {
        return false;
    };

    if path == AUTOBOOT_MODEL_PATH {
        // The autoboot path points at a raw disk blob whose URI always
        // parses; require the on-disk header magic so a blob-less image
        // never attempts an eager load (replaces the retired
        // llm-autoboot sentinel check, dropped 2026-09-21).
        return llm_engine::disk_blob_present(path);
    }

    path_exists(path)
}

pub const fn feature_available() -> bool {
    FEATURE_AVAILABLE
}

pub fn init(now_ticks: u64) {
    LAST_TICK.store(now_ticks, Ordering::Release);
    SERVICE_LOOPS.store(0, Ordering::Release);
    IDLE_LOOPS.store(0, Ordering::Release);
    MODE.store(RuntimeMode::Off as u8, Ordering::Release);
    PROFILE.store(ModelProfile::Small as u8, Ordering::Release);
    ENABLED.store(false, Ordering::Release);
    MEMORY_BUDGET_BYTES.store(DEFAULT_MEMORY_BUDGET_BYTES, Ordering::Release);
    KV_CACHE_BUDGET_BYTES.store(DEFAULT_KV_CACHE_BUDGET_BYTES, Ordering::Release);
    PROMPT_CACHE_ENTRIES.store(DEFAULT_PROMPT_CACHE_ENTRIES, Ordering::Release);
    MAX_CONTEXT_TOKENS.store(DEFAULT_CONTEXT_TOKENS, Ordering::Release);
    MODEL_REGISTRY.with_mut(|entries| *entries = [ModelRegistryEntry::empty(); MAX_MODEL_SLOTS]);
    MODEL_REGISTRY
        .selected_slot
        .store(UNSELECTED_SLOT, Ordering::Release);
    INITIALIZED.store(FEATURE_AVAILABLE, Ordering::Release);
}

/// `llm reset` (2026-09-18): no-reboot recovery for a corrupted persisted
/// config (/etc/agentic/llm.conf + llm-models.conf — suspected source of
/// degenerate model output after earlier crashing builds). Rewrites BOTH
/// files from factory defaults: the in-memory state is reset first (so the
/// saves can't persist corrupted values), then `save_config()`/
/// `save_model_registry()` overwrite the files. (`init()` itself does not
/// touch `PRIORITY/QUANT_PREF` — this does, matching the static initializers.)
/// A loaded model stays loaded — engine state recovery is `llm reload`.
pub fn reset_config(now_ticks: u64) -> bool {
    if !FEATURE_AVAILABLE || !INITIALIZED.load(Ordering::Acquire) {
        return false;
    }
    {
        let _config_guard = RUNTIME_CONFIG_LOCK.lock();
        LAST_TICK.store(now_ticks, Ordering::Release);
        ENABLED.store(false, Ordering::Release);
        MODE.store(RuntimeMode::Off as u8, Ordering::Release);
        PROFILE.store(ModelProfile::Small as u8, Ordering::Release);
        PRIORITY.store(Priority::RemoteFirst as u8, Ordering::Release);
        QUANT_PREF.store(QuantPref::Int8 as u8, Ordering::Release);
        MEMORY_BUDGET_BYTES.store(DEFAULT_MEMORY_BUDGET_BYTES, Ordering::Release);
        KV_CACHE_BUDGET_BYTES.store(DEFAULT_KV_CACHE_BUDGET_BYTES, Ordering::Release);
        PROMPT_CACHE_ENTRIES.store(DEFAULT_PROMPT_CACHE_ENTRIES, Ordering::Release);
        MAX_CONTEXT_TOKENS.store(DEFAULT_CONTEXT_TOKENS, Ordering::Release);
        MODEL_REGISTRY
            .with_mut(|entries| *entries = [ModelRegistryEntry::empty(); MAX_MODEL_SLOTS]);
        MODEL_REGISTRY
            .selected_slot
            .store(UNSELECTED_SLOT, Ordering::Release);
    }
    save_config() && save_model_registry()
}

pub fn tick(now_ticks: u64) {
    if !FEATURE_AVAILABLE || !INITIALIZED.load(Ordering::Acquire) {
        return;
    }

    LAST_TICK.store(now_ticks, Ordering::Release);
    if ENABLED.load(Ordering::Acquire) {
        SERVICE_LOOPS.fetch_add(1, Ordering::AcqRel);
    } else {
        IDLE_LOOPS.fetch_add(1, Ordering::AcqRel);
    }
}

pub fn set_enabled(enabled: bool, now_ticks: u64) -> bool {
    if !FEATURE_AVAILABLE || !INITIALIZED.load(Ordering::Acquire) {
        return false;
    }

    let _config_guard = RUNTIME_CONFIG_LOCK.lock();
    LAST_TICK.store(now_ticks, Ordering::Release);
    ENABLED.store(enabled, Ordering::Release);
    if enabled {
        if RuntimeMode::from_raw(MODE.load(Ordering::Acquire)) == RuntimeMode::Off {
            MODE.store(RuntimeMode::Shadow as u8, Ordering::Release);
        }
    } else {
        MODE.store(RuntimeMode::Off as u8, Ordering::Release);
    }
    true
}

pub fn set_mode(mode: RuntimeMode, now_ticks: u64) -> bool {
    if !FEATURE_AVAILABLE || !INITIALIZED.load(Ordering::Acquire) {
        return false;
    }

    let _config_guard = RUNTIME_CONFIG_LOCK.lock();
    LAST_TICK.store(now_ticks, Ordering::Release);
    MODE.store(mode as u8, Ordering::Release);
    ENABLED.store(mode != RuntimeMode::Off, Ordering::Release);
    true
}

pub fn set_profile(profile: ModelProfile, now_ticks: u64) -> bool {
    if !FEATURE_AVAILABLE || !INITIALIZED.load(Ordering::Acquire) {
        return false;
    }

    let _config_guard = RUNTIME_CONFIG_LOCK.lock();
    LAST_TICK.store(now_ticks, Ordering::Release);
    PROFILE.store(profile as u8, Ordering::Release);
    true
}

pub fn set_memory_budget_mb(memory_budget_mb: u32, now_ticks: u64) -> bool {
    if !FEATURE_AVAILABLE || !INITIALIZED.load(Ordering::Acquire) || memory_budget_mb < 16 {
        return false;
    }

    let bytes = u64::from(memory_budget_mb) * 1024 * 1024;
    let _config_guard = RUNTIME_CONFIG_LOCK.lock();
    LAST_TICK.store(now_ticks, Ordering::Release);
    MEMORY_BUDGET_BYTES.store(bytes, Ordering::Release);
    let kv_budget = core::cmp::min(bytes / 2, KV_CACHE_BUDGET_BYTES.load(Ordering::Acquire));
    KV_CACHE_BUDGET_BYTES.store(kv_budget, Ordering::Release);
    true
}

pub fn set_context_tokens(tokens: u32, now_ticks: u64) -> bool {
    if !FEATURE_AVAILABLE || !INITIALIZED.load(Ordering::Acquire) || tokens < 128 {
        return false;
    }

    LAST_TICK.store(now_ticks, Ordering::Release);
    MAX_CONTEXT_TOKENS.store(tokens, Ordering::Release);
    // 2026-10-20: a context change only reshapes the KV geometry at the
    // NEXT model load (`parse_pack` clamps `seq_len` to this), and the
    // load drops each model's KV prefix block store by field ownership —
    // but until then the live store's entries squat on their budget under
    // a seed that mixed in the OLD seq_len and can never resolve again.
    // Flush them now (memory hygiene; skips silently while an inference
    // is in flight — correctness never depends on it).
    let _ = llm_engine::invalidate_kv_prefix_stores();
    true
}

pub fn status() -> LlmRuntimeStatus {
    let registered_models = MODEL_REGISTRY
        .with_ref(|entries| entries.iter().filter(|entry| entry.active).count() as u32);
    let selected_slot = MODEL_REGISTRY.selected_slot.load(Ordering::Acquire);

    LlmRuntimeStatus {
        available: FEATURE_AVAILABLE,
        initialized: INITIALIZED.load(Ordering::Acquire),
        enabled: ENABLED.load(Ordering::Acquire),
        mode: RuntimeMode::from_raw(MODE.load(Ordering::Acquire)),
        profile: ModelProfile::from_raw(PROFILE.load(Ordering::Acquire)),
        priority: Priority::from_raw(PRIORITY.load(Ordering::Acquire)),
        memory_budget_bytes: MEMORY_BUDGET_BYTES.load(Ordering::Acquire),
        kv_cache_budget_bytes: KV_CACHE_BUDGET_BYTES.load(Ordering::Acquire),
        prompt_cache_entries: PROMPT_CACHE_ENTRIES.load(Ordering::Acquire),
        max_context_tokens: MAX_CONTEXT_TOKENS.load(Ordering::Acquire),
        registered_models,
        selected_model_slot: if selected_slot == UNSELECTED_SLOT {
            None
        } else {
            Some(u32::from(selected_slot))
        },
        service_loops: SERVICE_LOOPS.load(Ordering::Acquire),
        idle_loops: IDLE_LOOPS.load(Ordering::Acquire),
        last_tick: LAST_TICK.load(Ordering::Acquire),
    }
}
