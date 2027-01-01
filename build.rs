// build.rs — NexusAI OS kernel build script
//
// When the `micropython` feature is enabled this script:
//   1. Verifies the MicroPython submodule is present.
//   2. Invokes `make` inside micropython_port/ to build libmicropython.a.
//   3. Emits `cargo:rustc-link-*` directives so the Rust linker picks it up.
//
// When the feature is absent nothing happens and the built-in Python
// interpreter in src/kernel/python.rs is used instead.
//
// Additionally, this script reads `branding.yaml` and generates compile-time
// branding constants into `$OUT_DIR/branding_generated.rs`.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Deserialize;

// Pure, host-tested build logic (CI gap plan Task 2, 2026-09-29).
#[path = "build_support/pure.rs"]
mod build_support;

// Pure leaves shared with the kernel for the precomputed handbook RAG index
// (2026-10-26): the same splitter/embedder `src/kernel/rag.rs` runs and the
// same compiled-in corpus `src/kernel/handbook.rs` serves, so the blob packed
// here is bit-identical to live indexing (parity pinned by `handbook_tests`).
// Neither leaf carries crate attributes or `crate::` imports, so `#[path]`
// inclusion works unchanged.
#[allow(dead_code)]
#[path = "src/kernel/app_profile.rs"]
mod app_profile;
#[allow(dead_code)]
#[path = "src/drivers/edid_modes.rs"]
mod edid_modes;
#[allow(dead_code)] // build.rs only walks path/body; topic/blurb serve the kernel
#[path = "src/kernel/handbook_data.rs"]
mod handbook_data;
#[path = "src/kernel/rag_chunker.rs"]
mod rag_chunker;

// ── Branding config schema ────────────────────────────────────────────────────
#[derive(Deserialize)]
struct Branding {
    device_name: String,
    display_name: String,
    version: String,
    boot_logo: Vec<String>,
    #[serde(default)]
    boot_logo_bmp: String,
    #[serde(default)]
    boot_background_bmp: String,
    #[serde(default)]
    boot_wordmark: String,
    #[serde(default)]
    boot_company: String,
    log_prefix: String,
    shell_prompt: String,
    ssh_banner: String,
    http_server_id: String,
    // ── Device identity ───────────────────────────────────────────────────────
    #[serde(default)]
    device_id: String,
    #[serde(default)]
    serial_number: String,
    #[serde(default)]
    firmware_version: String,
    #[serde(default)]
    manufacturer: String,
    #[serde(default)]
    model: String,
    // ── Security certificates / keys ──────────────────────────────────────────
    #[serde(default)]
    tls_cert_pem: String,
    #[serde(default)]
    tls_key_pem: String,
    #[serde(default)]
    ca_cert_pem: String,
    #[serde(default)]
    ssh_host_key: String,
    // ── Screensaver ───────────────────────────────────────────────────────────
    #[serde(default)]
    screensaver_timeout_secs: u32,
    #[serde(default)]
    screensaver_style: String,
    // ── Display resolution policy ────────────────────────────────────────────
    #[serde(default = "default_display_resolution_policy")]
    display_resolution_policy: String,
    #[serde(default = "default_display_resolution_preference")]
    display_resolution_preference: Vec<String>,
    // ── DPI / UI scale override ──────────────────────────────────────────────
    #[serde(default)]
    dpi_scale_override: usize,
    // ── Filesystem encryption ─────────────────────────────────────────────────
    #[serde(default)]
    fs_encryption: bool,
    #[serde(default = "default_fs_key_persistence_strategy")]
    fs_key_persistence_strategy: String,
    #[serde(default)]
    fs_key_seed_path: String,
}

fn default_display_resolution_policy() -> String {
    "max_available".to_string()
}

fn default_display_resolution_preference() -> Vec<String> {
    vec![
        "fhd".to_string(),
        "fwxga".to_string(),
        "wxga".to_string(),
        "hd".to_string(),
    ]
}

fn default_fs_key_persistence_strategy() -> String {
    "ephemeral-random".to_string()
}

fn parse_env_bool(name: &str) -> Option<bool> {
    let value = std::env::var(name).ok()?;
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => panic!("{name} must be one of 1/0, true/false, yes/no, on/off"),
    }
}

fn parse_env_string(name: &str) -> Option<String> {
    let value = std::env::var(name).ok()?;
    let trimmed = value.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn cert_ascii_env(name: &str) -> String {
    match std::env::var(name) {
        Ok(value) => value,
        Err(std::env::VarError::NotPresent) => String::new(),
        Err(std::env::VarError::NotUnicode(_)) => {
            panic!("{name} must be valid UTF-8 containing exactly 32 ASCII hex characters when set")
        }
    }
}

/// Short git commit of the tree being built, with `-dirty` appended when the
/// working tree has uncommitted changes. Falls back to "unknown" outside a
/// git checkout (release tarballs, vendored builds) rather than failing the
/// build. Re-run is driven by the cargo:rerun-if-changed on .git/HEAD emitted
/// alongside, so a normal edit-build cycle does not re-shell per compile.
fn build_commit_string() -> String {
    use std::process::Command;
    let short = Command::new("git")
        .args(["rev-parse", "--short", "HEAD"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string());
    // Not dirt (board 2026-10-02, every 5B image read `-dirty`): the stale
    // agent worktrees under .claude/worktrees are tracked gitlinks that drift
    // on their own, and `make flash` rewrites the tracked
    // state/flash/flash-manifest.json on every run.  Neither is kernel input.
    let dirty = Command::new("git")
        .args([
            "status",
            "--porcelain",
            "--untracked-files=no",
            "--ignore-submodules=all",
            "--",
            ".",
            ":(exclude)state/flash",
        ])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .is_some_and(|o| !o.stdout.is_empty());
    build_support::build_id(short.as_deref(), dirty)
}

/// Read `branding.yaml` and emit `branding_generated.rs` into `$OUT_DIR`.
fn generate_branding(out_dir: &Path) {
    use std::fmt::Write as _;
    let manifest_dir =
        PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR not set"));
    // A vendor image names its own branding file (2026-12-21,
    // tools/vendor_image.py) so the tracked branding.yaml is never edited.
    println!("cargo:rerun-if-env-changed=NEXUSAI_BRANDING_FILE");
    let yaml_path = manifest_dir
        .join(parse_env_string("NEXUSAI_BRANDING_FILE").unwrap_or_else(|| "branding.yaml".into()));
    println!("cargo:rerun-if-changed={}", yaml_path.display());
    // boot.S is consumed by main.rs via `global_asm!(include_str!(...))`
    // — Cargo does not auto-track include_str! sources, so an edit to
    // boot.S would otherwise NOT trigger a rebuild and the kernel image
    // would silently use stale assembly (a real, observed footgun).
    println!("cargo:rerun-if-changed=src/boot.S");
    println!("cargo:rerun-if-env-changed=NEXUSAI_FS_ENCRYPTION_OVERRIDE");
    println!("cargo:rerun-if-env-changed=NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY");
    println!("cargo:rerun-if-env-changed=NEXUSAI_FS_KEY_SEED_PATH");
    // KEYS-4 (2026-09-29 gap review [security-crypto-trust-03/04]): per-device
    // identity files come from the provisioning bundle
    // (tools/provision_device.py) without rewriting branding.yaml — same
    // pattern as NEXUSAI_FS_KEY_SEED_PATH.  Paths are joined onto the repo
    // root, so absolute paths work unchanged.
    println!("cargo:rerun-if-env-changed=NEXUSAI_TLS_CERT_PEM_PATH");
    println!("cargo:rerun-if-env-changed=NEXUSAI_TLS_KEY_PEM_PATH");
    println!("cargo:rerun-if-env-changed=NEXUSAI_CA_CERT_PEM_PATH");
    println!("cargo:rerun-if-env-changed=NEXUSAI_SSH_HOST_KEY_PATH");
    // PQC-4a (2026-10-11): raw 1952-byte ML-DSA-65 OTA trust anchor (slot 0xF706).
    println!("cargo:rerun-if-env-changed=NEXUSAI_OTA_TRUSTED_MLDSA65_PUBKEY_PATH");
    println!("cargo:rerun-if-env-changed=NEXUSAI_OTA_ALLOW_CLASSICAL");
    println!("cargo:rerun-if-env-changed=NEXUSAI_ALLOW_CLASSICAL");
    // NXCB0001: hybrid bundle root and the board's tenant/group provisioning.
    println!("cargo:rerun-if-env-changed=NEXUSAI_CERT_ROOT_ED25519_PUBKEY_PATH");
    println!("cargo:rerun-if-env-changed=NEXUSAI_CERT_ROOT_MLDSA65_PUBKEY_PATH");
    println!("cargo:rerun-if-env-changed=NEXUSAI_CERT_TENANT");
    println!("cargo:rerun-if-env-changed=NEXUSAI_CERT_GROUP");
    println!("cargo:rerun-if-env-changed=NEXUSAI_CERT_ROOT_LAB_EXAMPLE");
    println!("cargo:rerun-if-env-changed=NEXUSAI_CERT_SYNC_HOST");
    println!("cargo:rerun-if-env-changed=NEXUSAI_CERT_SYNC_PORT");
    println!("cargo:rerun-if-env-changed=NEXUSAI_CERT_SYNC_PIN_SHA256");
    println!("cargo:rerun-if-env-changed=NEXUSAI_CERT_BOARD_SERIAL");
    // Fitted-RAM size baked into `highdram::configured_ram_gib()` via
    // `option_env!`.  Without a rerun trigger + explicit rustc-env, a stale
    // window survived an env change (2026-11-06: the QEMU MoE test swept the
    // 12 GiB window against an 8 GiB vm map baked from the default → boot
    // translation fault at the 8 GiB line).
    // Page pool size in MiB (`make flash PAGE_POOL_MB=<n>`, 2026-12-31),
    // read by `memory::init_dynamic_heap` on RK3588.  256..=1024.
    println!("cargo:rerun-if-env-changed=NEXUSAI_PAGE_POOL_MB");
    if let Ok(v) = std::env::var("NEXUSAI_PAGE_POOL_MB") {
        if !v.is_empty() {
            match v.parse::<u64>() {
                Ok(mb) if (256..=1024).contains(&mb) => {
                    println!("cargo:rustc-env=NEXUSAI_PAGE_POOL_MB={mb}");
                }
                _ => panic!("NEXUSAI_PAGE_POOL_MB must be 256..=1024 (MiB), got {v:?}"),
            }
        }
    }
    println!("cargo:rerun-if-env-changed=NEXUSAI_RAM_GB");
    if let Ok(v) = std::env::var("NEXUSAI_RAM_GB") {
        println!("cargo:rustc-env=NEXUSAI_RAM_GB={v}");
    }
    // Board residency policy override (2026-11-06, MoE): `allow` seeds
    // `llm resident allow` at boot — the OLMoE pack can never fit an 8 GB
    // board's 4 GiB high-DRAM window, so the MoE image streams on purpose.
    println!("cargo:rerun-if-env-changed=NEXUSAI_LLM_RESIDENT");
    if let Ok(v) = std::env::var("NEXUSAI_LLM_RESIDENT") {
        println!("cargo:rustc-env=NEXUSAI_LLM_RESIDENT={v}");
    }
    // MoE Q4 expert-slice RAM cache budget in MiB (2026-11-07): baked as the
    // default `MOE_Q4_SLICE_BUDGET_BYTES` via `option_env!` — 0/absent means
    // the cache starts disabled (console: `llm moe-cache <mb>`).  The moe
    // board variants set it (2816 MiB of the 4 GiB high-DRAM window).
    println!("cargo:rerun-if-env-changed=NEXUSAI_MOE_Q4_CACHE_MB");
    if let Ok(v) = std::env::var("NEXUSAI_MOE_Q4_CACHE_MB") {
        println!("cargo:rustc-env=NEXUSAI_MOE_Q4_CACHE_MB={v}");
    }
    // Default LLM memory budget in MiB (2026-11-08): the moe images bake 4400
    // so the Q2S pack (2158 MiB) clears the budget/2 residency rule.
    println!("cargo:rerun-if-env-changed=NEXUSAI_LLM_BUDGET_MB");
    if let Ok(v) = std::env::var("NEXUSAI_LLM_BUDGET_MB") {
        println!("cargo:rustc-env=NEXUSAI_LLM_BUDGET_MB={v}");
    }
    // EFS2 base LBA override (2026-11-06, MoE image): the 4.33 GB OLMoE pack
    // spans the default 4 GiB base, so image-orangepi-5b-moe moves the
    // volume to 5 GiB.  Read by `fs::FS_SD_BASE_LBA` via option_env.
    // Interaction log backup region on a NON-board medium (QEMU bench): the
    // first LBA of the 8 MiB region.  Read by `interaction_svc` via
    // option_env; the kernel refuses it on `soc-rk3588`, where the region's
    // place is fixed by the KV raw region.
    println!("cargo:rerun-if-env-changed=NEXUSAI_IO_BACKUP_LBA");
    if let Ok(v) = std::env::var("NEXUSAI_IO_BACKUP_LBA") {
        println!("cargo:rustc-env=NEXUSAI_IO_BACKUP_LBA={v}");
    }
    // Interaction log level 3 and the collector (owner decisions
    // 2026-12-09).  NEXUSAI_IO_COLLECTOR_LBA = first LBA of the vendor's
    // collector region (its size is in the marker on the medium); the
    // LEVEL / CHANNELS / RETENTION_DAYS values are the vendor's defaults,
    // overridable on the device (`log io config`).  NEXUSAI_IO_LOG_SEAL_PUBKEY
    // names a file holding the vendor's raw 1184-byte ML-KEM-768 public key:
    // text records are sealed to it and the device can never read them.  It
    // is a PUBLIC key; without one, level 3 captures nothing.
    for var in [
        "NEXUSAI_IO_COLLECTOR_LBA",
        "NEXUSAI_IO_LOG_LEVEL",
        "NEXUSAI_IO_LOG_CHANNELS",
        "NEXUSAI_IO_LOG_RETENTION_DAYS",
    ] {
        println!("cargo:rerun-if-env-changed={var}");
        if let Ok(v) = std::env::var(var) {
            println!("cargo:rustc-env={var}={v}");
        }
    }
    println!("cargo:rerun-if-env-changed=NEXUSAI_IO_LOG_SEAL_PUBKEY");
    {
        let out = std::path::Path::new(&std::env::var("OUT_DIR").expect("OUT_DIR"))
            .join("io_log_seal_pub.bin");
        let key = match std::env::var("NEXUSAI_IO_LOG_SEAL_PUBKEY") {
            Ok(path) if !path.trim().is_empty() => {
                let path = path.trim();
                println!("cargo:rerun-if-changed={path}");
                let key = std::fs::read(path)
                    .unwrap_or_else(|e| panic!("NEXUSAI_IO_LOG_SEAL_PUBKEY {path}: {e}"));
                assert!(
                    key.len() == 1184,
                    "NEXUSAI_IO_LOG_SEAL_PUBKEY {path}: want a raw 1184-byte ML-KEM-768 public key, got {} bytes",
                    key.len()
                );
                println!(
                    "cargo:warning=interaction log: text records sealed to key sha256={}",
                    sha256_hex_io(&key)
                );
                key
            }
            _ => Vec::new(),
        };
        std::fs::write(&out, key).expect("write io_log_seal_pub.bin");
    }
    println!("cargo:rerun-if-env-changed=NEXUSAI_FS_SD_BASE_LBA");
    if let Ok(v) = std::env::var("NEXUSAI_FS_SD_BASE_LBA") {
        println!("cargo:rustc-env=NEXUSAI_FS_SD_BASE_LBA={v}");
    }

    let yaml_content = std::fs::read_to_string(&yaml_path)
        .unwrap_or_else(|_| panic!("Cannot read {}", yaml_path.display()));
    let b: Branding = serde_saphyr::from_str(&yaml_content)
        .unwrap_or_else(|e| panic!("branding.yaml parse error: {e}"));
    let fs_encryption = parse_env_bool("NEXUSAI_FS_ENCRYPTION_OVERRIDE").unwrap_or(b.fs_encryption);
    let fs_key_persistence_strategy = parse_env_string("NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY")
        .unwrap_or_else(|| b.fs_key_persistence_strategy.to_lowercase());
    let fs_key_seed_path =
        parse_env_string("NEXUSAI_FS_KEY_SEED_PATH").unwrap_or_else(|| b.fs_key_seed_path.clone());
    // Single version identity (2026-09-29, TRUTH workstream; IEC 62304
    // §8.1.2). branding.yaml carries `{cargo_version}` placeholders so the
    // firmware version printed at boot and served over gRPC/OTA cannot drift
    // from Cargo.toml, which mgmt_api reports via CARGO_PKG_VERSION. Before
    // this one artefact carried 0.1.0, v0.6.1, "1.0" and
    // "DigiCyst-1.0.0-medical" at the same time.
    let cargo_version = std::env::var("CARGO_PKG_VERSION").unwrap_or_default();
    let version = b.version.replace("{cargo_version}", &cargo_version);
    let firmware_version = b
        .firmware_version
        .replace("{cargo_version}", &cargo_version);

    // Build the ASCII-art boot logo as a const slice of &str.
    let logo_lines: String = b.boot_logo.iter().fold(String::new(), |mut out, l| {
        let _ = writeln!(out, "    {l:?},");
        out
    });
    let display_pref_lines: String =
        b.display_resolution_preference
            .iter()
            .fold(String::new(), |mut out, l| {
                let _ = writeln!(out, "    {:?},", l.to_lowercase());
                out
            });

    // ── Certificate / key file embedding ──────────────────────────────────────
    // For each optional PEM path, if non-empty we tell Cargo to re-run when
    // the file changes and emit a const holding the raw bytes.
    // ── Boot image embedding ──────────────────────────────────────────────────
    let boot_logo_bmp_const = embed_optional_file(&manifest_dir, &b.boot_logo_bmp, "BOOT_LOGO_BMP");
    let boot_bg_bmp_const =
        embed_optional_file(&manifest_dir, &b.boot_background_bmp, "BOOT_BACKGROUND_BMP");

    let tls_cert_path =
        parse_env_string("NEXUSAI_TLS_CERT_PEM_PATH").unwrap_or_else(|| b.tls_cert_pem.clone());
    let tls_key_path =
        parse_env_string("NEXUSAI_TLS_KEY_PEM_PATH").unwrap_or_else(|| b.tls_key_pem.clone());
    let ca_cert_path =
        parse_env_string("NEXUSAI_CA_CERT_PEM_PATH").unwrap_or_else(|| b.ca_cert_pem.clone());
    let ssh_key_path =
        parse_env_string("NEXUSAI_SSH_HOST_KEY_PATH").unwrap_or_else(|| b.ssh_host_key.clone());
    if !ca_cert_path.is_empty() {
        // [security-crypto-trust-11]: nothing reads CA_CERT_PEM; inbound mTLS
        // trust is the signed ZTPN pin manifest.  CA-anchored client-chain
        // validation is planned (ROT workstream) and needs trusted time.
        println!(
            "cargo:warning=ca_cert_pem is embedded but NOT consumed by this kernel; \
             inbound mTLS trust is the signed pin manifest (docs/security/KEY_ROLES.md)"
        );
    }
    let tls_cert_const = embed_optional_file(&manifest_dir, &tls_cert_path, "TLS_CERT_PEM");
    let tls_key_const = embed_optional_file(&manifest_dir, &tls_key_path, "TLS_KEY_PEM");
    let ca_cert_const = embed_optional_file(&manifest_dir, &ca_cert_path, "CA_CERT_PEM");
    let ssh_key_const = embed_optional_file(&manifest_dir, &ssh_key_path, "SSH_HOST_KEY");
    let ota_mldsa_path =
        parse_env_string("NEXUSAI_OTA_TRUSTED_MLDSA65_PUBKEY_PATH").unwrap_or_default();
    let ota_mldsa_const = embed_optional_file(&manifest_dir, &ota_mldsa_path, "OTA_MLDSA65_PUBKEY");
    let role_mldsa_consts = [
        ("NEXUSAI_PIN_MLDSA65_PUBKEY_PATH", "PIN_MLDSA65_PUBKEY"),
        ("NEXUSAI_CONF_MLDSA65_PUBKEY_PATH", "CONF_MLDSA65_PUBKEY"),
        ("NEXUSAI_MIOT_MLDSA65_PUBKEY_PATH", "MIOT_MLDSA65_PUBKEY"),
        (
            "NEXUSAI_NETPOLICY_MLDSA65_PUBKEY_PATH",
            "NETPOLICY_MLDSA65_PUBKEY",
        ),
        (
            "NEXUSAI_SANDBOX_MLDSA65_PUBKEY_PATH",
            "SANDBOX_MLDSA65_PUBKEY",
        ),
        (
            "NEXUSAI_SSH_ADMIN_MLDSA65_PUBKEY_PATH",
            "SSH_ADMIN_MLDSA65_PUBKEY",
        ),
        ("NEXUSAI_MGMT_MLDSA65_PUBKEY_PATH", "MGMT_MLDSA65_PUBKEY"),
        (
            "NEXUSAI_MGMT_NEXT_MLDSA65_PUBKEY_PATH",
            "MGMT_NEXT_MLDSA65_PUBKEY",
        ),
    ]
    .map(|(env_name, const_name)| {
        println!("cargo:rerun-if-env-changed={env_name}");
        let path = parse_env_string(env_name).unwrap_or_default();
        embed_cert_root_key(&manifest_dir, &path, const_name, 1952)
    })
    .join("\n");
    let cert_root_ed_path =
        parse_env_string("NEXUSAI_CERT_ROOT_ED25519_PUBKEY_PATH").unwrap_or_default();
    let cert_root_ml_path =
        parse_env_string("NEXUSAI_CERT_ROOT_MLDSA65_PUBKEY_PATH").unwrap_or_default();
    let cert_root_ed_const = embed_cert_root_key(
        &manifest_dir,
        &cert_root_ed_path,
        "CERT_ROOT_ED25519_PUBKEY",
        32,
    );
    let cert_root_ml_const = embed_cert_root_key(
        &manifest_dir,
        &cert_root_ml_path,
        "CERT_ROOT_MLDSA65_PUBKEY",
        1952,
    );
    let cert_tenant = cert_ascii_env("NEXUSAI_CERT_TENANT");
    let cert_group = cert_ascii_env("NEXUSAI_CERT_GROUP");
    for (name, value) in [
        ("NEXUSAI_CERT_TENANT", &cert_tenant),
        ("NEXUSAI_CERT_GROUP", &cert_group),
    ] {
        assert!(
            value.is_empty() || build_support::cert_id_is_32_ascii_hex(value),
            "{name} must be exactly 32 ASCII hex characters when set"
        );
    }
    let cert_tenant_const = optional_string_const("CERT_TENANT", &cert_tenant);
    let cert_group_const = optional_string_const("CERT_GROUP", &cert_group);
    // Lab example root (2026-12-31, `make cert-example`): its private key
    // lies on the build machine.  The marker text exists ONLY here, so it is
    // in the kernel image exactly when that root is: the device prints it at
    // boot and in `cert status`, and `tools/flash_device.py` finds it in an
    // image and refuses to give that image a device identity (`--serial`).
    // Told by the Makefile's setting or by the root's own folder name, so a
    // build from `kernel.env` is marked too.  Keep the text equal to
    // `CERT_LAB_ROOT_MARKER` in tools/flash_device.py.
    let cert_root_is_lab = parse_env_string("NEXUSAI_CERT_ROOT_LAB_EXAMPLE").as_deref()
        == Some("1")
        || cert_root_ed_path.contains("cert-example");
    let cert_lab_marker_const = optional_string_const(
        "CERT_ROOT_LAB_MARKER",
        if cert_root_is_lab && !cert_root_ed_path.is_empty() {
            "NXCERT-LAB-EXAMPLE-ROOT"
        } else {
            ""
        },
    );
    // Online check-in destination (Plan D Task 2, 2026-11-26): configuration,
    // not code.  Absent host = sync disabled ("cert: sync not configured").
    // A host REQUIRES its leaf pin and a pin requires a host: the check-in
    // presents the board certificate, so it must never run unpinned (no
    // permissive-pin fallback for this host — review M1).  Bad values fail
    // the build like the other NEXUSAI_CERT_* variables.
    let cert_sync_host = cert_ascii_env("NEXUSAI_CERT_SYNC_HOST");
    let cert_sync_port_text = cert_ascii_env("NEXUSAI_CERT_SYNC_PORT");
    let cert_sync_pin_text = cert_ascii_env("NEXUSAI_CERT_SYNC_PIN_SHA256");
    assert!(
        cert_sync_host.is_empty() || build_support::cert_sync_host_valid(&cert_sync_host),
        "NEXUSAI_CERT_SYNC_HOST must be a DNS name or IPv4 literal ([A-Za-z0-9._-], <= 253 bytes)"
    );
    let cert_sync_port = build_support::cert_sync_port(&cert_sync_port_text)
        .expect("NEXUSAI_CERT_SYNC_PORT must be a decimal port 1..=65535 when set");
    let cert_sync_pin = if cert_sync_pin_text.is_empty() {
        None
    } else {
        Some(build_support::cert_sync_pin(&cert_sync_pin_text).expect(
            "NEXUSAI_CERT_SYNC_PIN_SHA256 must be 64 hex characters (SHA-256 of the \
             service leaf certificate DER), not all-zero / all-ones",
        ))
    };
    assert!(
        cert_sync_host.is_empty() == cert_sync_pin.is_none(),
        "NEXUSAI_CERT_SYNC_HOST and NEXUSAI_CERT_SYNC_PIN_SHA256 must be set together"
    );
    assert!(
        !cert_sync_host.is_empty() || cert_sync_port_text.is_empty(),
        "NEXUSAI_CERT_SYNC_PORT is set but NEXUSAI_CERT_SYNC_HOST is not"
    );
    let cert_sync_host_const = optional_string_const("CERT_SYNC_HOST", &cert_sync_host);
    // Board serial for renewed-identity adoption (Plan D Task 3, 2026-11-26).
    // Deliberately NOT branding.yaml `serial_number`: that one is a single
    // repo-wide value ("DC-2026-000001" in every dev build), it is not
    // provisionable per device without rewriting branding.yaml, and it is an
    // input to the FS key derivation (`key_hierarchy::derive_key_material`),
    // so re-provisioning it would re-key the encrypted volume.  Absent = the
    // board never looks for a renewal (`cert status` says so).
    let cert_board_serial = cert_ascii_env("NEXUSAI_CERT_BOARD_SERIAL");
    assert!(
        cert_board_serial.is_empty() || build_support::cert_board_serial_valid(&cert_board_serial),
        "NEXUSAI_CERT_BOARD_SERIAL must be 1..=32 printable ASCII characters (the serial the \
         certificate service enrolled for this board)"
    );
    let cert_board_serial_const = optional_string_const("CERT_BOARD_SERIAL", &cert_board_serial);
    let cert_sync_pin_const = match cert_sync_pin {
        None => String::from("pub const CERT_SYNC_PIN_SHA256: Option<[u8; 32]> = None;"),
        Some(pin) => format!("pub const CERT_SYNC_PIN_SHA256: Option<[u8; 32]> = Some({pin:?});"),
    };
    // `device-seed` (2026-12-21): the seed is made on the card at first
    // boot; an embedded one would be shared by every copy of the image.
    assert!(
        fs_key_persistence_strategy != "device-seed" || fs_key_seed_path.is_empty(),
        "NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=device-seed must not embed a seed \
         (unset NEXUSAI_FS_KEY_SEED_PATH)"
    );
    let fs_seed_const =
        embed_optional_file(&manifest_dir, &fs_key_seed_path, "FS_KEY_PROVISIONING_SEED");

    let generated = format!(
        r#"// Auto-generated from branding.yaml — do not edit by hand.
pub const DEVICE_NAME: &str = {device_name:?};
pub const DISPLAY_NAME: &str = {display_name:?};
pub const VERSION: &str = {version:?};
pub const BOOT_LOGO_LINES: &[&str] = &[
{logo_lines}];
// ── Boot images ───────────────────────────────────────────────────────────
{boot_logo_bmp_const}
{boot_bg_bmp_const}
pub const BOOT_WORDMARK: &str = {boot_wordmark:?};
pub const BOOT_COMPANY: &str = {boot_company:?};
pub const LOG_PREFIX: &str = {log_prefix:?};
pub const SHELL_PROMPT: &str = {shell_prompt:?};
pub const SSH_BANNER: &str = {ssh_banner:?};
pub const HTTP_SERVER_ID: &str = {http_server_id:?};

// ── Device identity ───────────────────────────────────────────────────────
pub const DEVICE_ID: &str = {device_id:?};
pub const SERIAL_NUMBER: &str = {serial_number:?};
pub const FIRMWARE_VERSION: &str = {firmware_version:?};
/// Short git commit of the tree this image was built from, plus `-dirty`
/// when the working tree had uncommitted changes (2026-09-22).
///
/// Added because "which build is on the board?" became a recurring, costly
/// question during camera bring-up: a command would be missing while its own
/// help text was present, and board output had to be reasoned about without
/// knowing which fixes it contained. Several conclusions were drawn from
/// stale builds. Printed at boot and by `camera diag` so the answer is never
/// inferred again.
pub const BUILD_COMMIT: &str = {build_commit:?};
pub const MANUFACTURER: &str = {manufacturer:?};
pub const MODEL: &str = {model:?};

// ── Security certificates / keys ──────────────────────────────────────────
{tls_cert_const}
{tls_key_const}
{ca_cert_const}
{ssh_key_const}

// ── Screensaver ────────────────────────────────────────────────────────────
pub const SCREENSAVER_TIMEOUT_SECS: u32 = {screensaver_timeout_secs};
pub const SCREENSAVER_STYLE: &str = {screensaver_style:?};

// ── Display resolution policy ──────────────────────────────────────────────
pub const DISPLAY_RESOLUTION_POLICY: &str = {display_resolution_policy:?};
pub const DISPLAY_RESOLUTION_PREFERENCE: &[&str] = &[
{display_pref_lines}];

// ── DPI / UI scale override (0 = auto) ─────────────────────────────────────
pub const DPI_SCALE_OVERRIDE: usize = {dpi_scale_override};

// ── Filesystem encryption ──────────────────────────────────────────────────
pub const FS_ENCRYPTION_ENABLED: bool = {fs_encryption};
pub const FS_KEY_PERSISTENCE_STRATEGY: &str = {fs_key_persistence_strategy:?};
{fs_seed_const}
// PQC-4a: raw ML-DSA-65 OTA trust anchor (slot 0xF706), build env only.
{ota_mldsa_const}
// Role-scoped ML-DSA-65 trust anchors for signed configuration and manifests.
{role_mldsa_consts}
// NXCB0001 certificate bundle root + tenant/group, build env only.
{cert_root_ed_const}
{cert_root_ml_const}
{cert_tenant_const}
{cert_group_const}
{cert_lab_marker_const}
{cert_sync_host_const}
pub const CERT_SYNC_PORT: u16 = {cert_sync_port};
{cert_sync_pin_const}
{cert_board_serial_const}
"#,
        device_name = b.device_name,
        display_name = b.display_name,
        version = version,
        logo_lines = logo_lines,
        boot_logo_bmp_const = boot_logo_bmp_const,
        boot_bg_bmp_const = boot_bg_bmp_const,
        boot_wordmark = b.boot_wordmark,
        boot_company = b.boot_company,
        log_prefix = b.log_prefix,
        shell_prompt = b.shell_prompt,
        ssh_banner = b.ssh_banner,
        http_server_id = b.http_server_id,
        device_id = b.device_id,
        serial_number = b.serial_number,
        firmware_version = firmware_version,
        build_commit = build_commit_string(),
        manufacturer = b.manufacturer,
        model = b.model,
        tls_cert_const = tls_cert_const,
        tls_key_const = tls_key_const,
        ca_cert_const = ca_cert_const,
        ssh_key_const = ssh_key_const,
        screensaver_timeout_secs = b.screensaver_timeout_secs,
        screensaver_style = b.screensaver_style,
        display_resolution_policy = b.display_resolution_policy.to_lowercase(),
        display_pref_lines = display_pref_lines,
        fs_encryption = fs_encryption,
        fs_key_persistence_strategy = fs_key_persistence_strategy,
        fs_seed_const = fs_seed_const,
        ota_mldsa_const = ota_mldsa_const,
        role_mldsa_consts = role_mldsa_consts,
        cert_root_ed_const = cert_root_ed_const,
        cert_root_ml_const = cert_root_ml_const,
        cert_tenant_const = cert_tenant_const,
        cert_group_const = cert_group_const,
        cert_lab_marker_const = cert_lab_marker_const,
        cert_sync_host_const = cert_sync_host_const,
        cert_sync_port = cert_sync_port,
        cert_sync_pin_const = cert_sync_pin_const,
        cert_board_serial_const = cert_board_serial_const,
        dpi_scale_override = b.dpi_scale_override,
    );

    let dest = out_dir.join("branding_generated.rs");
    std::fs::write(&dest, generated)
        .unwrap_or_else(|e| panic!("Failed to write {}: {e}", dest.display()));
}

/// Emit a `pub const NAME: Option<&[u8]>` for an optional file path.
/// Returns the Rust source fragment. When the path is empty, emits `None`.
fn embed_optional_file(manifest_dir: &Path, rel_path: &str, const_name: &str) -> String {
    embed_optional_file_inner(manifest_dir, rel_path, const_name, None)
}

fn embed_cert_root_key(
    manifest_dir: &Path,
    rel_path: &str,
    const_name: &str,
    expected_len: usize,
) -> String {
    embed_optional_file_inner(manifest_dir, rel_path, const_name, Some(expected_len))
}

fn embed_optional_file_inner(
    manifest_dir: &Path,
    rel_path: &str,
    const_name: &str,
    expected_len: Option<usize>,
) -> String {
    use std::fmt::Write as _;
    if rel_path.is_empty() {
        return format!("pub const {const_name}: Option<&[u8]> = None;");
    }
    let abs = manifest_dir.join(rel_path);
    assert!(
        abs.exists(),
        "branding.yaml: {const_name} references {rel_path:?} \
         but the file does not exist at {}",
        abs.display()
    );
    println!("cargo:rerun-if-changed={rel_path}");
    // Encode file contents as a byte-string literal so it is embedded at
    // compile time without needing include_bytes! (which cannot take a
    // variable path).
    let bytes =
        std::fs::read(&abs).unwrap_or_else(|e| panic!("Cannot read {}: {e}", abs.display()));
    if let Some(expected) = expected_len {
        assert!(
            build_support::cert_key_len_matches(&bytes, expected),
            "{const_name} must reference exactly {expected} bytes when set; \
             {rel_path} contains {} bytes",
            bytes.len()
        );
    }
    let hex: String = bytes.iter().fold(String::new(), |mut out, b| {
        let _ = write!(out, "0x{b:02X},");
        out
    });
    format!("pub const {const_name}: Option<&[u8]> = Some(&[{hex}]);")
}

fn optional_string_const(const_name: &str, value: &str) -> String {
    if value.is_empty() {
        format!("pub const {const_name}: Option<&str> = None;")
    } else {
        format!("pub const {const_name}: Option<&str> = Some({value:?});")
    }
}

fn emit_rerun_if_changed_recursive(path: &std::path::Path) {
    let Ok(metadata) = std::fs::metadata(path) else {
        return;
    };

    if metadata.is_file() {
        println!("cargo:rerun-if-changed={}", path.display());
        return;
    }

    let Ok(entries) = std::fs::read_dir(path) else {
        return;
    };

    for entry in entries.flatten() {
        emit_rerun_if_changed_recursive(&entry.path());
    }
}

/// Scan `assets/rknpu_matvec/` for `.rknnblob` files (regcmd blobs
/// pre-compiled by `tools/rknpu_compile_matvec.py` using
/// `rknn-toolkit2` on a host machine) and emit a generated Rust
/// source file at `$OUT_DIR/rknpu2_matvec_blobs.rs` defining a
/// `RKNPU2_MATVEC_BLOBS: &[RknpuRegcmdBlob]` static slice.
///
/// File-name convention is what encodes the geometry: each blob is
/// expected to be named `<rows>x<cols>x<row_bytes>_m<mode>.rknnblob`,
/// e.g. `8192x3072x1616_m10.rknnblob` for an 8192×3072 INT4-MM-INT4
/// matvec with 1616 packed bytes per row.  Parser is strict —
/// unrecognised filenames are skipped with a `cargo:warning`.
///
/// When the assets directory is absent or empty, the generated file
/// declares an empty slice and the kernel-side
/// `lookup_rknpu2_matvec_regcmd` returns `None` for every query, so
/// the NPU path returns `Err(())` and the LLM engine falls back to
/// CPU SDOT cleanly.  This is the default state today.
/// Read the sibling `<name>.offsets` file for a `<name>.rknnblob`, returning
/// the 3 baked address patch byte offsets `(in, wt, out)`.  The file holds
/// three whitespace/comma-separated decimal integers (emitted by
/// `tools/rknpu_capture_int4.sh` / `tools/rknpu_diff_offsets.py`, or the INT8
/// generator's `170 242 458`).  Any problem — missing file, wrong count,
/// non-numeric — yields `u32::MAX` sentinels so the blob refuses dispatch
/// (fail closed to CPU) rather than DMA into stale baked addresses.
fn read_rknpu_blob_offsets(blob_path: &Path) -> (u32, u32, u32) {
    const NONE: (u32, u32, u32) = (u32::MAX, u32::MAX, u32::MAX);
    let offsets_path = blob_path.with_extension("offsets");
    println!("cargo:rerun-if-changed={}", offsets_path.display());
    let Ok(contents) = std::fs::read_to_string(&offsets_path) else {
        return NONE;
    };
    let vals: Vec<u32> = contents
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|s| !s.is_empty())
        .filter_map(|s| s.parse::<u32>().ok())
        .collect();
    if vals.len() == 3 {
        (vals[0], vals[1], vals[2])
    } else {
        println!(
            "cargo:warning=rknpu_matvec: {} has {} offset field(s), expected 3 — blob will not dispatch",
            offsets_path.display(),
            vals.len()
        );
        NONE
    }
}

const RKNPU2_REG_INPUT: u16 = 0x1070; // CNA_FEATURE_DATA_ADDR
const RKNPU2_REG_WEIGHT: u16 = 0x1110; // CNA_DCOMP_ADDR0
const RKNPU2_REG_OUTPUT: u16 = 0x4020; // DPU_DST_BASE_ADD
const RKNPU2_REG_WEIGHT_BYTES: u16 = 0x1030; // CNA weight_bytes this task fetches
const RKNPU2_REG_KCHUNK: u16 = 0x1088; // CNA FC_DATA_SIZE1 = this task's K-chunk cols

/// Parse `len0=.. len1=.. ...` fields (in order) from a `.tasklens` sidecar
/// — a snapshot of the v10 capture module's `stats` debugfs file
/// (`tools/rknpu_capture_int4.sh`). Returns `None` if no `len0=` field is
/// found (no sidecar present — an old single-task capture, or an INT8 blob).
fn read_task_lengths(tasklens_path: &Path) -> Option<Vec<u32>> {
    println!("cargo:rerun-if-changed={}", tasklens_path.display());
    let contents = std::fs::read_to_string(tasklens_path).ok()?;
    let mut lens = Vec::new();
    let mut i = 0usize;
    loop {
        let key = format!("len{i}=");
        let Some(pos) = contents.find(&key) else {
            break;
        };
        let rest = &contents[pos + key.len()..];
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        let Ok(n) = digits.parse::<u32>() else {
            break;
        };
        lens.push(n);
        i += 1;
    }
    if lens.is_empty() {
        None
    } else {
        Some(lens)
    }
}

/// Per-task scan result: the three address patch offsets (byte offsets into
/// the WHOLE blob, `base` already added) plus the two VALUE fields we need for
/// correct per-task buffer chunking — `weight_bytes` (reg 0x1030, the exact
/// byte count this task's CNA fetches from the weight buffer) and `kchunk`
/// (reg 0x1088 `FC_DATA_SIZE1`, this task's K-dimension column count). Decoded
/// from a real capture 2026-07-15: the tasks are a K-chunk split (e.g.
/// 8192/768 for 8960 cols), NOT an even split, so the dispatcher must offset
/// each task's weight/input PA by the ACCUMULATED actual per-task sizes.
struct TaskScan {
    in_off: u32,
    wt_off: u32,
    out_off: u32,
    weight_bytes: u32,
    kchunk: u32,
}

/// Scan one task's regcmd bytes for the known registers — a direct Rust port
/// of `tools/rknpu_scan_task_offsets.py::scan_task` extended with the two
/// chunk-size value fields. Each RKNPU2 regcmd entry is an 8-byte NPUOP
/// (`op<<48 | value<<16 | reg`, little-endian): the register's 32-bit VALUE is
/// at byte `entry_index*8 + 2` (used both as the patch offset for address regs
/// and read directly for the size regs).
fn scan_task_regs(task_data: &[u8], base: usize) -> TaskScan {
    const NONE: u32 = u32::MAX;
    let mut s = TaskScan {
        in_off: NONE,
        wt_off: NONE,
        out_off: NONE,
        weight_bytes: 0,
        kchunk: 0,
    };
    let n = task_data.len() / 8;
    for i in 0..n {
        let entry = u64::from_le_bytes(task_data[i * 8..i * 8 + 8].try_into().unwrap());
        let reg = (entry & 0xFFFF) as u16;
        let val = ((entry >> 16) & 0xFFFF_FFFF) as u32;
        let val_off = (base + i * 8 + 2) as u32;
        match reg {
            r if r == RKNPU2_REG_INPUT => s.in_off = val_off,
            r if r == RKNPU2_REG_WEIGHT => s.wt_off = val_off,
            r if r == RKNPU2_REG_OUTPUT => s.out_off = val_off,
            r if r == RKNPU2_REG_WEIGHT_BYTES => s.weight_bytes = val,
            r if r == RKNPU2_REG_KCHUNK => s.kchunk = val,
            _ => {}
        }
    }
    s
}

/// Scan `assets/rknpu_matvec/` for `.rknnblob` files that carry a sibling
/// `.tasklens` sidecar (the v10 capture-script convention — a real multi-task
/// int4 matmul submit, as opposed to the single flat-address-triple blobs
/// `generate_rknpu2_matvec_blobs` handles) and emit
/// `$OUT_DIR/rknpu2_multitask_blobs.rs` defining
/// `RKNPU2_MULTITASK_BLOBS: &[RknpuMultiTaskRegcmdBlob]`.
///
/// Per-task patch offsets are discovered by direct register-ID scan (see
/// `scan_task_regs`) rather than differential diffing: we know the exact
/// register that carries each address, so there is no ambiguity to resolve
/// the way `read_rknpu_blob_offsets`'s diff-based approach has for
/// single-task blobs. A task missing an address it needs (input/weight on
/// every task; output on at least one) makes the WHOLE blob refuse dispatch
/// (`has_patch_offsets()` returns false) — fail closed, matching every other
/// blob-offset convention in this file.
// 2026-10-29 (IEC 62304 §5.5.2): the {:?} on canonicalized blob paths is
// load-bearing codegen quoting — include_bytes! needs a string literal, and
// the suggested .display() would emit bare path tokens.
#[allow(clippy::unnecessary_debug_formatting)]
fn generate_rknpu2_multitask_blobs(out_dir: &Path) {
    use std::fmt::Write as _;
    struct Entry {
        rows: u32,
        cols: u32,
        row_bytes: u32,
        mode: u32,
        path: PathBuf,
        // (offset, len, in_off, wt_off, out_off, weight_bytes, kchunk) per task.
        tasks: Vec<(u32, u32, u32, u32, u32, u32, u32)>,
    }

    let manifest_dir =
        PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR not set"));
    let asset_dir = manifest_dir.join("assets/rknpu_matvec");
    println!("cargo:rerun-if-changed=assets/rknpu_matvec");

    let mut entries: Vec<Entry> = Vec::new();
    if asset_dir.is_dir() {
        for entry in std::fs::read_dir(&asset_dir)
            .unwrap_or_else(|e| panic!("cannot read {}: {e}", asset_dir.display()))
        {
            let Ok(entry) = entry else { continue };
            let path = entry.path();
            if path.extension().and_then(|x| x.to_str()) != Some("rknnblob") {
                continue;
            }
            // Only multi-task-captured blobs (v10) carry a .tasklens sidecar;
            // single-task blobs (old captures, INT8 mode-2) are handled by
            // generate_rknpu2_matvec_blobs instead — skip them here.
            let tasklens_path = path.with_extension("tasklens");
            let Some(task_lens) = read_task_lengths(&tasklens_path) else {
                continue;
            };
            let Some(stem) = path.file_stem().and_then(|x| x.to_str()) else {
                continue;
            };
            let Some((geom, mode_str)) = stem.split_once("_m") else {
                continue;
            };
            let parts: Vec<&str> = geom.split('x').collect();
            if parts.len() != 3 {
                continue;
            }
            let (Ok(rows), Ok(cols), Ok(row_bytes), Ok(mode)) = (
                parts[0].parse::<u32>(),
                parts[1].parse::<u32>(),
                parts[2].parse::<u32>(),
                mode_str.parse::<u32>(),
            ) else {
                continue;
            };

            let Ok(data) = std::fs::read(&path) else {
                continue;
            };
            let total: u32 = task_lens.iter().sum();
            if total as usize != data.len() {
                println!(
                    "cargo:warning=rknpu_multitask: {} tasklens total {} != blob size {} — skipping",
                    path.display(),
                    total,
                    data.len()
                );
                continue;
            }

            let mut tasks = Vec::new();
            let mut base = 0usize;
            for &len in &task_lens {
                if len == 0 {
                    continue;
                }
                let s = scan_task_regs(&data[base..base + len as usize], base);
                tasks.push((
                    base as u32,
                    len,
                    s.in_off,
                    s.wt_off,
                    s.out_off,
                    s.weight_bytes,
                    s.kchunk,
                ));
                base += len as usize;
            }
            if tasks.is_empty() {
                continue;
            }
            entries.push(Entry {
                rows,
                cols,
                row_bytes,
                mode,
                path,
                tasks,
            });
        }
    }
    entries.sort_by_key(|e| (e.rows, e.cols, e.row_bytes, e.mode));

    let mut generated = String::new();
    generated.push_str(
        "// AUTO-GENERATED by build.rs::generate_rknpu2_multitask_blobs — do not edit.\n",
    );
    generated.push_str("// Source: assets/rknpu_matvec/*.rknnblob + sibling *.tasklens sidecars\n");
    generated.push_str("//\n");
    generated.push_str("// Empty by default; populated by running tools/rknpu_capture_int4.sh\n");
    generated.push_str("// (v10 capture module) on real hardware and copying the resulting\n");
    generated.push_str(
        "// <geom>_m10.rknnblob + <geom>_m10.tasklens pairs into assets/rknpu_matvec/.\n",
    );
    for (i, e) in entries.iter().enumerate() {
        let _ = writeln!(
            generated,
            "static RKNPU2_MULTITASK_TASKS_{i}: &[RknpuTaskDescriptor] = &["
        );
        for (offset, len, in_off, wt_off, out_off, weight_bytes, kchunk) in &e.tasks {
            let _ = writeln!(generated, "    RknpuTaskDescriptor {{ offset: {offset}, len: {len}, in_off: {in_off}, wt_off: {wt_off}, out_off: {out_off}, weight_bytes: {weight_bytes}, kchunk: {kchunk} }},");
        }
        generated.push_str("];\n");
    }
    generated.push_str("pub static RKNPU2_MULTITASK_BLOBS: &[RknpuMultiTaskRegcmdBlob] = &[\n");
    for (i, e) in entries.iter().enumerate() {
        let abs = e.path.canonicalize().unwrap_or_else(|_| e.path.clone());
        let _ = writeln!(generated, "    RknpuMultiTaskRegcmdBlob {{ rows: {}, cols: {}, row_bytes: {}, mode: {}, tasks: RKNPU2_MULTITASK_TASKS_{}, regcmd: include_bytes!({:?}) }},",
            e.rows, e.cols, e.row_bytes, e.mode, i, abs);
    }
    generated.push_str("];\n");

    let out_path = out_dir.join("rknpu2_multitask_blobs.rs");
    std::fs::write(&out_path, &generated)
        .unwrap_or_else(|e| panic!("cannot write {}: {e}", out_path.display()));

    if !entries.is_empty() {
        let dispatchable = entries
            .iter()
            .filter(|e| {
                !e.tasks.is_empty()
                    && e.tasks
                        .iter()
                        .all(|(_, _, i, w, _, _, _)| *i != u32::MAX && *w != u32::MAX)
                    && e.tasks.iter().any(|(_, _, _, _, o, _, _)| *o != u32::MAX)
            })
            .count();
        println!(
            "cargo:warning=rknpu_multitask: {} multi-task blob(s) bundled, {} dispatchable (in+wt on every task, out on >=1)",
            entries.len(),
            dispatchable
        );
    }
}

// 2026-10-29 (IEC 62304 §5.5.2): the {:?} on canonicalized blob paths is
// load-bearing codegen quoting — include_bytes! needs a string literal, and
// the suggested .display() would emit bare path tokens.
#[allow(clippy::unnecessary_debug_formatting)]
fn generate_rknpu2_matvec_blobs(out_dir: &Path) {
    use std::fmt::Write as _;
    let manifest_dir =
        PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR not set"));
    let asset_dir = manifest_dir.join("assets/rknpu_matvec");
    println!("cargo:rerun-if-changed=assets/rknpu_matvec");

    let mut entries: Vec<(u32, u32, u32, u32, PathBuf)> = Vec::new();
    // Batched (M>1) prefill-GEMM blobs, kept in a SEPARATE registry so the
    // single-token GEMV path and its tests/lookups stay untouched. Tuple is
    // (rows, cols, row_bytes, mode, batch, path).
    let mut batched_entries: Vec<(u32, u32, u32, u32, u32, PathBuf)> = Vec::new();
    // Vendor-captured blobs (`<R>x<C>x<B>_cap_m<mode>.rknnblob`), a THIRD
    // registry (2026-10-07, the vendor-vs-generated int4 A/B experiment):
    // a captured blob must NEVER serve the generated-table lookups — its
    // baked addresses came from a live librknnrt run and its patch offsets
    // are recovered, not generated.  `has_patch_offsets()` fail-closed
    // applies unchanged (an incomplete capture carries NO_PATCH_OFFSET).
    let mut captured_entries: Vec<(u32, u32, u32, u32, PathBuf)> = Vec::new();
    if asset_dir.is_dir() {
        for entry in std::fs::read_dir(&asset_dir)
            .unwrap_or_else(|e| panic!("cannot read {}: {e}", asset_dir.display()))
        {
            let Ok(entry) = entry else { continue };
            let path = entry.path();
            if path.extension().and_then(|x| x.to_str()) != Some("rknnblob") {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|x| x.to_str()) else {
                continue;
            };
            // Parse "<rows>x<cols>x<row_bytes>_m<mode>"
            let Some((geom, mode_str)) = stem.split_once("_m") else {
                println!(
                    "cargo:warning=rknpu_matvec: ignoring {} (no _m<mode> suffix)",
                    path.display()
                );
                continue;
            };
            // Optional `_cap` suffix (vendor-captured blob): routed to
            // RKNPU2_MATVEC_BLOBS_CAPTURED, never the generated tables.
            // Stripped BEFORE `_b<M>` so `<geom>_b<M>_cap_m<mode>` parses.
            let (geom, captured) = match geom.strip_suffix("_cap") {
                Some(shape) => (shape, true),
                None => (geom, false),
            };
            // Optional `_b<M>` batch suffix (prefill GEMM): "<R>x<C>x<B>_b<M>_m<mode>".
            // Absent => batch 1 (single-token matvec) routed to RKNPU2_MATVEC_BLOBS.
            let (geom, batch) = match geom.split_once("_b") {
                Some((shape, m_str)) => match m_str.parse::<u32>() {
                    Ok(m) if m >= 1 => (shape, m),
                    _ => {
                        println!(
                            "cargo:warning=rknpu_matvec: ignoring {} (bad _b<M> batch suffix)",
                            path.display()
                        );
                        continue;
                    }
                },
                None => (geom, 1u32),
            };
            let parts: Vec<&str> = geom.split('x').collect();
            if parts.len() != 3 {
                println!(
                    "cargo:warning=rknpu_matvec: ignoring {} (expected RxCxB[_b<M>]_m<mode>)",
                    path.display()
                );
                continue;
            }
            let (Ok(rows), Ok(cols), Ok(row_bytes), Ok(mode)) = (
                parts[0].parse::<u32>(),
                parts[1].parse::<u32>(),
                parts[2].parse::<u32>(),
                mode_str.parse::<u32>(),
            ) else {
                println!(
                    "cargo:warning=rknpu_matvec: ignoring {} (non-numeric geometry)",
                    path.display()
                );
                continue;
            };
            if captured {
                captured_entries.push((rows, cols, row_bytes, mode, path));
            } else if batch > 1 {
                batched_entries.push((rows, cols, row_bytes, mode, batch, path));
            } else {
                entries.push((rows, cols, row_bytes, mode, path));
            }
        }
    }
    // Deterministic order so cargo's hash of the generated file
    // stays stable across rebuilds.
    entries.sort_by_key(|e| (e.0, e.1, e.2, e.3));
    // Deterministic batched order too: (batch, rows, cols, row_bytes, mode).
    batched_entries.sort_by_key(|e| (e.4, e.0, e.1, e.2, e.3));
    captured_entries.sort_by_key(|e| (e.0, e.1, e.2, e.3));

    // Stub-blob mode: when `rknpu-stub-blobs` Cargo feature is active and
    // no real blobs are present, emit synthetic entries with sentinel
    // `mode = 0xFFFF_FFFF` so the kernel-side lookup function rejects
    // them (CPU SDOT fallback runs).  This lets CI builds satisfy the
    // "blobs bundled" check without ever risking a runtime dispatch
    // against fake instruction streams.
    let stub_mode_active =
        std::env::var("CARGO_FEATURE_RKNPU_STUB_BLOBS").is_ok() && entries.is_empty();
    let stub_entries: Vec<(u32, u32, u32, u32)> = if stub_mode_active {
        read_rknpu_geometries(&manifest_dir.join("tools/rknpu_geometries.json"))
            .map(|geoms| {
                geoms
                    .into_iter()
                    .map(|g| (g.rows, g.cols, g.row_bytes, 0xFFFF_FFFFu32))
                    .collect()
            })
            .unwrap_or_default()
    } else {
        Vec::new()
    };

    let mut generated = String::new();
    generated
        .push_str("// AUTO-GENERATED by build.rs::generate_rknpu2_matvec_blobs — do not edit.\n");
    generated.push_str("// Source: assets/rknpu_matvec/*.rknnblob\n");
    generated.push_str("//\n");
    generated.push_str("// Empty by default; populated by running\n");
    generated.push_str("// `tools/rknpu_compile_matvec.py` on a host with rknn-toolkit2.\n");
    if stub_mode_active {
        generated.push_str("//\n");
        generated.push_str("// STUB-BLOB MODE: rknpu-stub-blobs feature is active.  The entries\n");
        generated
            .push_str("// below carry sentinel mode 0xFFFF_FFFF and a 4-byte 'STUB' payload\n");
        generated.push_str("// — `lookup_rknpu2_matvec_regcmd` rejects them at runtime so the\n");
        generated.push_str("// NPU dispatch ALWAYS falls back to CPU SDOT.\n");
        generated.push_str(
            "pub static RKNPU2_STUB_PAYLOAD: &[u8] = &[0x53, 0x54, 0x55, 0x42]; // 'STUB'\n",
        );
    }
    generated.push_str("pub static RKNPU2_MATVEC_BLOBS: &[RknpuRegcmdBlob] = &[\n");
    for (rows, cols, row_bytes, mode, path) in &entries {
        // `include_bytes!` paths are resolved relative to the source
        // file doing the include — but our generated file lives in
        // OUT_DIR, so we have to give an absolute path here.
        let abs = path.canonicalize().unwrap_or_else(|_| path.clone());
        // Sibling `<name>.offsets` carries the 3 baked address patch
        // offsets ("in wt out", whitespace/comma-separated decimals),
        // discovered by the capture pipeline's differential diff. Absent
        // => u32::MAX sentinels (blob refuses dispatch — fail closed).
        let (in_off, wt_off, out_off) = read_rknpu_blob_offsets(path);
        let _ = writeln!(generated, "    RknpuRegcmdBlob {{ rows: {rows}, cols: {cols}, row_bytes: {row_bytes}, mode: {mode}, in_off: {in_off}, wt_off: {wt_off}, out_off: {out_off}, regcmd: include_bytes!({abs:?}) }},");
    }
    for (rows, cols, row_bytes, mode) in &stub_entries {
        // Stub blobs never dispatch (sentinel mode); give them sentinel
        // offsets too so `has_patch_offsets()` is uniformly false for them.
        let _ = writeln!(generated, "    RknpuRegcmdBlob {{ rows: {}, cols: {}, row_bytes: {}, mode: 0x{:08X}, in_off: {NO_OFF}, wt_off: {NO_OFF}, out_off: {NO_OFF}, regcmd: RKNPU2_STUB_PAYLOAD }},",
            rows, cols, row_bytes, mode, NO_OFF = u32::MAX);
    }
    generated.push_str("];\n");

    // Batched (M>1) prefill-GEMM registry — separate static, empty by default.
    generated.push_str("pub static RKNPU2_MATVEC_BLOBS_BATCHED: &[RknpuBatchedRegcmdBlob] = &[\n");
    for (rows, cols, row_bytes, mode, batch, path) in &batched_entries {
        let abs = path.canonicalize().unwrap_or_else(|_| path.clone());
        let (in_off, wt_off, out_off) = read_rknpu_blob_offsets(path);
        let _ = writeln!(generated, "    RknpuBatchedRegcmdBlob {{ batch: {batch}, rows: {rows}, cols: {cols}, row_bytes: {row_bytes}, mode: {mode}, in_off: {in_off}, wt_off: {wt_off}, out_off: {out_off}, regcmd: include_bytes!({abs:?}) }},");
    }
    generated.push_str("];\n");

    // Vendor-captured registry (2026-10-07): same `RknpuRegcmdBlob` shape as
    // the generated table, disjoint static — nothing looks here by accident;
    // only `npu bench-capture` and future capture-replay code read it.
    generated.push_str("pub static RKNPU2_MATVEC_BLOBS_CAPTURED: &[RknpuRegcmdBlob] = &[\n");
    for (rows, cols, row_bytes, mode, path) in &captured_entries {
        let abs = path.canonicalize().unwrap_or_else(|_| path.clone());
        let (in_off, wt_off, out_off) = read_rknpu_blob_offsets(path);
        let _ = writeln!(generated, "    RknpuRegcmdBlob {{ rows: {rows}, cols: {cols}, row_bytes: {row_bytes}, mode: {mode}, in_off: {in_off}, wt_off: {wt_off}, out_off: {out_off}, regcmd: include_bytes!({abs:?}) }},");
    }
    generated.push_str("];\n");

    let out_path = out_dir.join("rknpu2_matvec_blobs.rs");
    std::fs::write(&out_path, &generated)
        .unwrap_or_else(|e| panic!("cannot write {}: {e}", out_path.display()));

    // Batched (M>1) prefill-GEMM tier visibility (2026-10-06): the batched
    // registry is invisible to the M=1 coverage report below (separate
    // static by design), so surface its own count — a staged `_b<M>` blob
    // that silently failed the grammar would otherwise only show up as a
    // SKIPPED `npu int8-batched-selftest` on the board.
    println!(
        "cargo:warning=rknpu_matvec: {} batched (M>1) prefill-GEMM blob(s) bundled — RKNPU2_MATVEC_BLOBS_BATCHED",
        batched_entries.len()
    );
    println!(
        "cargo:warning=rknpu_matvec: {} vendor-captured blob(s) bundled — RKNPU2_MATVEC_BLOBS_CAPTURED",
        captured_entries.len()
    );

    // Per-model coverage report.  Cross-reference the captured set
    // against `tools/rknpu_geometries.json` and bucket by model so a
    // partial stage ("Phi-3.5 only") is visible.  Falls back to the
    // simple count when the manifest is unreadable.
    let bundled_keys: std::collections::BTreeSet<(u32, u32, u32, u32)> = entries
        .iter()
        .map(|(r, c, b, m, _)| (*r, *c, *b, *m))
        .collect();
    let manifest_path = manifest_dir.join("tools/rknpu_geometries.json");
    println!("cargo:rerun-if-changed=tools/rknpu_geometries.json");
    let per_model_report = read_rknpu_geometries(&manifest_path)
        .map(|geoms| build_coverage_report(&geoms, &bundled_keys));

    // INT8 (mode 2) coverage scores against ITS OWN manifest.  The legacy
    // table above cross-references the pre-int8 mode-10 manifest, which
    // reported healthy int8 stages as "[CPU] 0/5" — the blobs were fine,
    // the report was measuring the wrong era's geometry list.
    let int8_manifest_path = manifest_dir.join("tools/rknpu_int8_geometries.json");
    println!("cargo:rerun-if-changed=tools/rknpu_int8_geometries.json");
    let int8_report = read_rknpu_geometries(&int8_manifest_path)
        .map(|geoms| build_coverage_report(&geoms, &bundled_keys));
    if let Some(report) = &int8_report {
        for (model, (have, want)) in &report.per_model {
            let marker = if *have == *want {
                "READY"
            } else if *have == 0 {
                "CPU  "
            } else {
                "PART "
            };
            println!("cargo:warning=rknpu_matvec: INT8 [{marker}] {model:18} {have}/{want}");
        }
    }

    match (entries.is_empty(), per_model_report) {
        (true, Some(report)) if stub_mode_active => {
            println!(
                "cargo:warning=rknpu_matvec: STUB-BLOB MODE — {} sentinel entries bundled, NPU dispatch DISABLED",
                stub_entries.len()
            );
            println!(
                "cargo:warning=rknpu_matvec: this build runs the LLM matvec on CPU SDOT; do NOT ship to production"
            );
            for (model, (_have, want)) in &report.per_model {
                println!("cargo:warning=rknpu_matvec:   [STUB] {model:18} 0/{want}");
            }
        }
        (true, Some(report)) => {
            println!(
                "cargo:warning=rknpu_matvec: 0 of {} geometries bundled — every LLM falls back to CPU SDOT",
                report.total_geom
            );
            for (model, (have, want)) in &report.per_model {
                println!("cargo:warning=rknpu_matvec:   {model:18} {have}/{want}");
            }
            println!(
                "cargo:warning=rknpu_matvec: run `sudo make stage-rknpu-blobs` on Orange Pi 5 to populate"
            );
        }
        (true, None) => {
            println!(
                "cargo:warning=rknpu_matvec: 0 blobs bundled (run tools/rknpu_compile_matvec.py to populate)"
            );
        }
        (false, Some(report)) => {
            println!(
                "cargo:warning=rknpu_matvec: {} of {} geometries bundled",
                entries.len(),
                report.total_geom
            );
            for (model, (have, want)) in &report.per_model {
                let marker = if *have == *want {
                    "READY"
                } else if *have == 0 {
                    "CPU  "
                } else {
                    "PART "
                };
                println!("cargo:warning=rknpu_matvec: INT4/Q4 [{marker}] {model:18} {have}/{want}");
            }
        }
        (false, None) => {
            println!(
                "cargo:warning=rknpu_matvec: bundled {} regcmd blob(s) — NPU dispatch ready for those geometries",
                entries.len()
            );
        }
    }
    // INT8 (mode 2) open-source blobs — generated by `make gen-rknpu-int8-blobs`
    // via the vendored GPL-3 `tools/rknpu_int8_gen/` host tool (mtx512-based).
    // These are NOT counted in the INT4 per-model coverage above (which
    // cross-references `tools/rknpu_geometries.json`, the INT4 mode-10
    // manifest).  Report them separately so they are clearly visible.
    let int8_blob_count = entries.iter().filter(|(_, _, _, m, _)| *m == 2).count();
    if int8_blob_count > 0 {
        println!(
            "cargo:warning=rknpu_matvec: {int8_blob_count} INT8 (mode 2) open-source blob(s) bundled — rknpu_run_llm_int8_matvec ready"
        );
    }
}

/// Scan `assets/rknpu_conv/` for `.rknnblob` files (direct-conv `KxK` int8
/// regcmd blobs produced by `tools/rknpu_int8_gen --conv2d <W> <H> <Cin>
/// <Cout> [K] <out.rknnblob>` — the open-source mtx512-based generator,
/// same provenance as the mode-2 matvec blobs) and emit
/// `$OUT_DIR/rknpu2_conv_blobs.rs` defining a
/// `RKNPU2_CONV_BLOBS: &[RknpuConvBlob]` static slice.
///
/// File-name convention encodes the geometry:
/// `conv<W>x<H>xc<Cin>x<Cout>k<K>_m<mode>.rknnblob`, e.g.
/// `conv32x32xc32x32k3_m2.rknnblob` for a 32x32 feature map, Cin=Cout=32,
/// 3x3 kernel, `RKNN_INT8_MM_INT8_TO_INT32` (mode 2).  Parser is strict —
/// unrecognised filenames are skipped with a `cargo:warning`.
///
/// Each blob's sibling `<name>.offsets` carries the 3 baked address patch
/// byte offsets (input/weights/output) read via `read_rknpu_blob_offsets`;
/// the generator's `main.c` writes the sidecar automatically for every
/// blob.  Absent/malformed => `u32::MAX` sentinels and the blob refuses
/// dispatch (fail closed, same convention as the matvec registry).
///
/// When the directory is absent or empty, the generated file declares an
/// empty slice and `npu conv2d-selftest` reports SKIPPED — no error.
// (width, height, cin, cout, ksize, mode, depthwise, path)
type ConvBlobEntry = (u32, u32, u32, u32, u32, u32, bool, PathBuf);

// 2026-10-29 (IEC 62304 §5.5.2): the {:?} on canonicalized blob paths is
// load-bearing codegen quoting — include_bytes! needs a string literal, and
// the suggested .display() would emit bare path tokens.
#[allow(clippy::unnecessary_debug_formatting)]
fn generate_rknpu2_conv_blobs(out_dir: &Path) {
    use std::fmt::Write as _;
    let manifest_dir =
        PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR not set"));
    let asset_dir = manifest_dir.join("assets/rknpu_conv");
    println!("cargo:rerun-if-changed=assets/rknpu_conv");

    let mut entries: Vec<ConvBlobEntry> = Vec::new();
    if asset_dir.is_dir() {
        for entry in std::fs::read_dir(&asset_dir)
            .unwrap_or_else(|e| panic!("cannot read {}: {e}", asset_dir.display()))
        {
            let Ok(entry) = entry else { continue };
            let path = entry.path();
            if path.extension().and_then(|x| x.to_str()) != Some("rknnblob") {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|x| x.to_str()) else {
                continue;
            };
            // Parse "conv<W>x<H>xc<Cin>x<Cout>k<K>_m<mode>" or the depthwise
            // form "dwconv<W>x<H>xc<C>k<K>_m<mode>" (groups == C ⇒ Cin == Cout).
            let Some((geom, mode_str)) = stem.split_once("_m") else {
                println!(
                    "cargo:warning=rknpu_conv: ignoring {} (no _m<mode> suffix)",
                    path.display()
                );
                continue;
            };
            let (geom, depthwise) = match geom.strip_prefix("dwconv") {
                Some(g) => (g, true),
                None => {
                    if let Some(g) = geom.strip_prefix("conv") {
                        (g, false)
                    } else {
                        println!(
                        "cargo:warning=rknpu_conv: ignoring {} (expected [dw]conv<W>x<H>xc<Cin>[x<Cout>]k<K>_m<mode>)",
                        path.display()
                    );
                        continue;
                    }
                }
            };
            // "<W>x<H>xc<Cin>x<Cout>k<K>" / "<W>x<H>xc<C>k<K>"
            let parts: Vec<&str> = geom.split("xc").collect();
            if parts.len() != 2 {
                println!(
                    "cargo:warning=rknpu_conv: ignoring {} (expected [dw]conv<W>x<H>xc<Cin>[x<Cout>]k<K>_m<mode>)",
                    path.display()
                );
                continue;
            }
            let wh: Vec<&str> = parts[0].split('x').collect();
            let (cin_part, rest) = if depthwise {
                match parts[1].split_once('k') {
                    Some((c, k)) => (c, format!("{c}k{k}")),
                    None => ("", String::new()),
                }
            } else {
                match parts[1].split_once('x') {
                    Some((c, r)) => (c, r.to_string()),
                    None => ("", String::new()),
                }
            };
            let (cout_part, k_part) = if let Some((co, k)) = rest.split_once('k') {
                (co.to_string(), k.to_string())
            } else {
                println!(
                    "cargo:warning=rknpu_conv: ignoring {} (missing k<K> kernel size)",
                    path.display()
                );
                continue;
            };
            if wh.len() != 2 || cin_part.is_empty() {
                println!(
                    "cargo:warning=rknpu_conv: ignoring {} (expected [dw]conv<W>x<H>xc<Cin>[x<Cout>]k<K>_m<mode>)",
                    path.display()
                );
                continue;
            }
            let parts = wh;
            let (Ok(width), Ok(height), Ok(mode)) = (
                parts[0].parse::<u32>(),
                parts[1].parse::<u32>(),
                mode_str.parse::<u32>(),
            ) else {
                println!(
                    "cargo:warning=rknpu_conv: ignoring {} (non-numeric geometry)",
                    path.display()
                );
                continue;
            };
            let (Ok(cin), Ok(cout), Ok(ksize)) = (
                cin_part.parse::<u32>(),
                cout_part.parse::<u32>(),
                k_part.parse::<u32>(),
            ) else {
                println!(
                    "cargo:warning=rknpu_conv: ignoring {} (non-numeric geometry)",
                    path.display()
                );
                continue;
            };
            entries.push((width, height, cin, cout, ksize, mode, depthwise, path));
        }
    }
    // Deterministic order so cargo's hash of the generated file stays
    // stable across rebuilds.
    entries.sort_by_key(|e| (e.0, e.1, e.2, e.3, e.4, e.5, e.6));

    let mut generated = String::new();
    generated
        .push_str("// AUTO-GENERATED by build.rs::generate_rknpu2_conv_blobs — do not edit.\n");
    generated.push_str("// Source: assets/rknpu_conv/*.rknnblob + sibling *.offsets sidecars\n");
    generated.push_str("//\n");
    generated.push_str("// Populated by `tools/rknpu_int8_gen/rknpu_int8_gen --conv2d <W> <H>\n");
    generated
        .push_str("// <Cin> <Cout> [K] <out.rknnblob>` (mode 2 = RKNN_INT8_MM_INT8_TO_INT32).\n");
    generated.push_str("pub static RKNPU2_CONV_BLOBS: &[RknpuConvBlob] = &[\n");
    for (width, height, cin, cout, ksize, mode, depthwise, path) in &entries {
        // `include_bytes!` paths resolve relative to the including file —
        // our generated file lives in OUT_DIR, so emit absolute paths.
        let abs = path.canonicalize().unwrap_or_else(|_| path.clone());
        let (in_off, wt_off, out_off) = read_rknpu_blob_offsets(path);
        let _ = writeln!(generated, "    RknpuConvBlob {{ width: {width}, height: {height}, cin: {cin}, cout: {cout}, ksize: {ksize}, mode: {mode}, depthwise: {depthwise}, in_off: {in_off}, wt_off: {wt_off}, out_off: {out_off}, regcmd: include_bytes!({abs:?}) }},");
    }
    generated.push_str("];\n");

    let out_path = out_dir.join("rknpu2_conv_blobs.rs");
    std::fs::write(&out_path, &generated)
        .unwrap_or_else(|e| panic!("cannot write {}: {e}", out_path.display()));

    if entries.is_empty() {
        println!(
            "cargo:warning=rknpu_conv: 0 conv2d blobs bundled — `npu conv2d-selftest` will report SKIPPED (run tools/rknpu_int8_gen --conv2d to populate)"
        );
    } else {
        let dispatchable = entries
            .iter()
            .filter(|e| read_rknpu_blob_offsets(&e.7) != (u32::MAX, u32::MAX, u32::MAX))
            .count();
        println!(
            "cargo:warning=rknpu_conv: bundled {} conv2d blob(s), {} dispatchable — npu_conv2d_selftest ready for those geometries",
            entries.len(),
            dispatchable
        );
    }
}

/// One entry from `tools/rknpu_geometries.json`.  Only the fields we need
/// for the coverage report.
#[derive(Debug)]
struct GeomEntry {
    model: String,
    rows: u32,
    cols: u32,
    row_bytes: u32,
    mode: u32,
}

struct CoverageReport {
    total_geom: usize,
    /// model name → (have, want) — `have` is bundled-and-listed,
    /// `want` is total listed.  `BTreeMap` so the report order is stable.
    per_model: std::collections::BTreeMap<String, (u32, u32)>,
}

/// Tiny ad-hoc JSON reader for `rknpu_geometries.json`.  Avoids pulling
/// in a JSON dependency in the build script.  Returns None on any parse
/// or IO error — callers fall back to the simpler report.
fn read_rknpu_geometries(path: &Path) -> Option<Vec<GeomEntry>> {
    let raw = std::fs::read_to_string(path).ok()?;
    let mut entries = Vec::new();
    // Scan for objects carrying a `"model"` key, format-agnostic: the
    // manifests get round-tripped through pretty-printers (2026-08-23:
    // `json.dump(indent=1)` broke the old `{ "model":`-prefix match and
    // silently killed the whole INT8 coverage report).  Geometry entries
    // contain no nested objects, so the enclosing braces are the nearest
    // `{` before the key and the nearest `}` after it.  The file's `_doc`
    // strings are documentation, not geometry (and never contain a quoted
    // `"model"` key).
    let mut cursor = 0;
    while let Some(start) = raw[cursor..].find("\"model\"") {
        let abs = cursor + start;
        let open = raw[..abs].rfind('{')?;
        let end = raw[abs..].find('}').map(|e| abs + e + 1)?;
        let obj = &raw[open..end];
        let model = extract_str(obj, "model")?;
        let rows = extract_num(obj, "rows")?;
        let cols = extract_num(obj, "cols")?;
        let row_bytes = extract_num(obj, "row_bytes")?;
        let mode = extract_num(obj, "mode")?;
        entries.push(GeomEntry {
            model,
            rows,
            cols,
            row_bytes,
            mode,
        });
        cursor = end;
    }
    if entries.is_empty() {
        None
    } else {
        Some(entries)
    }
}

fn extract_str(obj: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let key_pos = obj.find(&needle)?;
    let after = &obj[key_pos + needle.len()..];
    let colon = after.find(':')?;
    let rest = &after[colon + 1..];
    let open = rest.find('"')?;
    let close = rest[open + 1..].find('"')?;
    Some(rest[open + 1..open + 1 + close].to_string())
}

/// The Realtek Bluetooth controller patch (2026-12-19): linux-firmware
/// `rtl_bt/rtl8852bu_fw.bin`, staged by `make stage-rtl8852bu-fw`, embedded
/// only under feature `bt-usb`.  Never committed.
fn generate_rtl_bt_blob(out_dir: &Path) {
    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let fw = manifest_dir.join(".state/rtl_bt/rtl8852bu_fw.bin");
    println!("cargo:rerun-if-changed=.state/rtl_bt/rtl8852bu_fw.bin");
    println!("cargo:rerun-if-env-changed=RTL8852BU_FW_SHA256");
    let want = std::env::var("CARGO_FEATURE_BT_USB").is_ok();
    let mut g =
        String::from("// AUTO-GENERATED by build.rs::generate_rtl_bt_blob - do not edit.\n");
    if want && fw.is_file() {
        use sha2::Digest as _;
        let bytes = std::fs::read(&fw).expect("read .state/rtl_bt/rtl8852bu_fw.bin");
        let got = hex_lower(&sha2::Sha256::digest(&bytes));
        match std::env::var("RTL8852BU_FW_SHA256") {
            Ok(pin) if !pin.trim().is_empty() => assert!(
                got == pin.trim().to_ascii_lowercase(),
                "rtl8852bu_fw.bin sha256 {got} != pinned RTL8852BU_FW_SHA256; re-run make stage-rtl8852bu-fw"
            ),
            _ => println!("cargo:warning=rtl_bt: embedding controller patch sha256={got} UNPINNED"),
        }
        g.push_str(&format!(
            "pub fn firmware() -> Option<&'static [u8]> {{ Some(include_bytes!(r\"{}\")) }}\n",
            fw.display()
        ));
    } else {
        g.push_str("pub fn firmware() -> Option<&'static [u8]> { None }\n");
    }
    std::fs::write(out_dir.join("rtl_bt_blob.rs"), g).unwrap();
}

fn generate_rtw8852b_blob(out_dir: &Path) {
    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let fw = manifest_dir.join(".state/rtw89/rtw8852b_fw-2.bin");
    println!("cargo:rerun-if-changed=.state/rtw89/rtw8852b_fw-2.bin");
    println!("cargo:rerun-if-env-changed=RTW8852B_FW_SHA256");
    let want = std::env::var("CARGO_FEATURE_WIFI_RTL8852BE").is_ok();
    let mut g =
        String::from("// AUTO-GENERATED by build.rs::generate_rtw8852b_blob - do not edit.\n");
    if want && fw.is_file() {
        use sha2::Digest as _;
        let bytes = std::fs::read(&fw).expect("read .state/rtw89/rtw8852b_fw-2.bin");
        let got = hex_lower(&sha2::Sha256::digest(&bytes));
        match std::env::var("RTW8852B_FW_SHA256") {
            Ok(pin) if !pin.trim().is_empty() => assert!(
                got == pin.trim().to_ascii_lowercase(),
                "rtw8852b_fw-2.bin sha256 {got} != pinned RTW8852B_FW_SHA256; re-run make stage-rtw8852b-fw"
            ),
            _ => println!("cargo:warning=rtw8852b: embedding firmware sha256={got} UNPINNED"),
        }
        g.push_str(&format!(
            "pub fn firmware() -> Option<&'static [u8]> {{ Some(include_bytes!(r\"{}\")) }}\n",
            fw.display()
        ));
    } else {
        g.push_str("pub fn firmware() -> Option<&'static [u8]> { None }\n");
    }
    std::fs::write(out_dir.join("rtw8852b_blob.rs"), g).unwrap();
}

fn generate_mali_blobs(out_dir: &Path) {
    use std::fmt::Write as _;
    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let asset_dir = manifest_dir.join("assets/mali");
    println!("cargo:rerun-if-changed=assets/mali");

    let stub = std::env::var("CARGO_FEATURE_MALI_STUB_BLOBS").is_ok();
    let fw_path = asset_dir.join("mali_csffw.bin");
    let have_fw = fw_path.is_file() && !stub;

    // Gap review 2026-10-10 N7: the Makefile pins MALI_CSFFW_SHA256 but
    // checked it only at fetch time, and `stage-mali-csffw-auto` skipped
    // the check when the file already existed — a swapped blob in
    // assets/mali/ shipped unnoticed.  Re-hash what is actually embedded.
    // The pin arrives via the exported Makefile variable; a direct `cargo
    // build` without it only warns, a mismatch under the pin fails the build.
    println!("cargo:rerun-if-env-changed=MALI_CSFFW_SHA256");
    if have_fw {
        use sha2::Digest as _;
        let bytes = std::fs::read(&fw_path).expect("read assets/mali/mali_csffw.bin");
        let got = hex_lower(&sha2::Sha256::digest(&bytes));
        match std::env::var("MALI_CSFFW_SHA256") {
            Ok(want) if !want.trim().is_empty() => {
                let want = want.trim().to_ascii_lowercase();
                assert!(
                    got == want,
                    "assets/mali/mali_csffw.bin sha256 {got} != pinned MALI_CSFFW_SHA256 {want}; \
                     re-run `make stage-mali-csffw` or update the pin deliberately"
                );
            }
            _ => println!(
                "cargo:warning=mali: embedding assets/mali/mali_csffw.bin sha256={got} UNPINNED \
                 (set MALI_CSFFW_SHA256 / build through make to enforce the pin)"
            ),
        }
    }

    let mut g = String::new();
    g.push_str("// AUTO-GENERATED by build.rs::generate_mali_blobs — do not edit.\n");
    if have_fw {
        writeln!(g, "pub fn is_stub() -> bool {{ false }}").unwrap();
        writeln!(
            g,
            "pub fn csf_firmware() -> Option<&'static [u8]> {{ Some(include_bytes!(r\"{}\")) }}",
            fw_path.display()
        )
        .unwrap();
    } else {
        // Sentinel: 4 non-magic bytes; is_stub()==true blocks runtime dispatch.
        writeln!(g, "pub fn is_stub() -> bool {{ true }}").unwrap();
        writeln!(
            g,
            "pub fn csf_firmware() -> Option<&'static [u8]> {{ Some(&[0xDE,0xAD,0xBE,0xEF]) }}"
        )
        .unwrap();
    }
    // Shader lookup: scan assets/mali/shaders/*.valhallblob by file stem.
    let sh_dir = asset_dir.join("shaders");
    let mut arms = String::new();
    if !stub && sh_dir.is_dir() {
        for e in std::fs::read_dir(&sh_dir).into_iter().flatten().flatten() {
            let p = e.path();
            if p.extension().and_then(|x| x.to_str()) == Some("valhallblob") {
                if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
                    writeln!(
                        arms,
                        "        {:?} => Some(include_bytes!(r\"{}\")),",
                        stem,
                        p.display()
                    )
                    .unwrap();
                }
            }
        }
    }
    writeln!(g, "pub fn shader(name: &str) -> Option<&'static [u8]> {{").unwrap();
    writeln!(g, "    match name {{\n{arms}        _ => None,\n    }}").unwrap();
    writeln!(g, "}}").unwrap();

    std::fs::write(out_dir.join("mali_blobs.rs"), g).unwrap();
}

fn extract_num(obj: &str, key: &str) -> Option<u32> {
    let needle = format!("\"{key}\"");
    let key_pos = obj.find(&needle)?;
    let after = &obj[key_pos + needle.len()..];
    let colon = after.find(':')?;
    let rest = after[colon + 1..].trim_start();
    let end = rest.find(|c: char| !c.is_ascii_digit())?;
    rest[..end].parse().ok()
}

fn build_coverage_report(
    geoms: &[GeomEntry],
    bundled: &std::collections::BTreeSet<(u32, u32, u32, u32)>,
) -> CoverageReport {
    let mut per_model: std::collections::BTreeMap<String, (u32, u32)> =
        std::collections::BTreeMap::new();
    for g in geoms {
        let slot = per_model.entry(g.model.clone()).or_insert((0, 0));
        slot.1 += 1;
        if bundled.contains(&(g.rows, g.cols, g.row_bytes, g.mode)) {
            slot.0 += 1;
        }
    }
    CoverageReport {
        total_geom: geoms.len(),
        per_model,
    }
}

fn main() {
    // ── Blob LBA vs OTA window guard (gap review 2026-10-10, OTA-6) ──────────
    // On RK3588 the real EFS2 volume lives at `fs::FS_SD_BASE_LBA` (4 GiB),
    // far above any blob LBA, so this guard is NOT about the FS region --
    // that collision was already closed by N1 (`ota_doorbell_plan.rs`,
    // `fs.rs`'s DwmmcSd arm). It is about a misconfigured `NEXUSAI_*_LBA`
    // override placing a blob LBA inside the A/B OTA window itself (BCB at
    // LBA 16383 through slot B's end at 147456), where a doorbell-driven
    // OTA write would silently corrupt the staged blob.
    //
    // `build.rs` runs as a separate pre-build process and cannot import
    // `src/kernel/ota_doorbell_plan.rs` (that module compiles into the
    // kernel crate, not available at build-script time), so the one
    // constant this guard needs is duplicated here. KEEP IN SYNC BY HAND
    // with `ota_doorbell_plan::OTA_WINDOW_HI_LBA` (pinned against the
    // skeleton's `bootctl.rs` by the host test `window_matches_bootctl`) --
    // if that constant ever moves, update this one too.
    const BUILD_RS_OTA_WINDOW_HI_LBA: u64 = 147_456;

    let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR not set"));

    // ── Build identity ────────────────────────────────────────────────────────
    // Git short hash (+ -dirty) baked into the kernel so the running image is
    // always self-identifying: printed in the boot banner and by `uname`.
    // Ends the "is the board running the kernel I just flashed?" guesswork —
    // compare the banner hash against `git log --oneline -1` on the host.
    println!("cargo:rerun-if-changed=.git/HEAD");
    println!("cargo:rerun-if-changed=.git/index");
    let build_id = build_commit_string();
    println!("cargo:rustc-env=NEXUSAI_BUILD_GIT={build_id}");
    // ── Console-notices default (2026-10-27) ─────────────────────────────
    // Boot/background status lines are log-only by default (the
    // kernel::console_log::status_note gate); the QEMU expect scenarios that
    // grep those lines from the serial transcript build with
    // NEXUSAI_CONSOLE_NOTICES=1 because boot-phase lines print before any
    // runtime `console notices on` could take effect.
    println!("cargo:rerun-if-env-changed=NEXUSAI_CONSOLE_NOTICES");
    if std::env::var("NEXUSAI_CONSOLE_NOTICES").as_deref() == Ok("1") {
        println!("cargo:rustc-env=NEXUSAI_CONSOLE_NOTICES_DEFAULT=1");
    }
    // ── Batched NPU prefill default (2026-12-05) ─────────────────────────
    // On by default, armed per model by the load-time bit-exact self-check
    // (drivers::npu::npu_int8_prefill_self_arm).  NEXUSAI_NPU_PREFILL_BATCH=0
    // bakes it off (per-token prefill; `npu prefill-batch on` still works).
    println!("cargo:rerun-if-env-changed=NEXUSAI_NPU_PREFILL_BATCH");
    if std::env::var("NEXUSAI_NPU_PREFILL_BATCH").as_deref() == Ok("0") {
        println!("cargo:rustc-env=NEXUSAI_NPU_PREFILL_BATCH_DEFAULT=0");
    }
    // ── Baked static IPv4 default (2026-11-21) ───────────────────────────
    // NEXUSAI_NET_STATIC="a.b.c.d/prefix [gw a.b.c.d] [dns a.b.c.d]" (the
    // `net config static` grammar; `make … NET_STATIC=…`).  Board images use
    // a per-boot filesystem key, so /etc/net.conf does not survive a reboot;
    // kernel::netcfg applies this at boot when no saved config exists.  The
    // kernel parses and validates it — an address is configuration, not a
    // secret (SOC2 CC8.1: the value is part of the reviewed build inputs).
    // Wi-Fi network baked into the image (2026-12-20, owner): `make flash
    // WIFI_SSID=<name> WIFI_PASSWORD=<password>` (or WIFI_PASSWORD_FILE=<a
    // file whose first line is the password>) -> drivers::wifi_net::baked,
    // joined at boot.  The board images use a per-boot filesystem key, so
    // nothing saved on the device survives a reboot; this does.
    // SECURITY: the password is stored IN CLEAR in the kernel image on the
    // boot medium (offline card read: out of scope in SECURITY.md, stated
    // here all the same).  It goes into a file in OUT_DIR, never into a
    // `cargo:rustc-env` line or a warning, so no build log carries it.
    // Layout: [ssid_len u8][ssid][password]; an empty file = nothing baked.
    for v in [
        "NEXUSAI_WIFI_SSID",
        "NEXUSAI_WIFI_PASSWORD",
        "NEXUSAI_WIFI_PASSWORD_FILE",
    ] {
        println!("cargo:rerun-if-env-changed={v}");
    }
    {
        let ssid = std::env::var("NEXUSAI_WIFI_SSID").unwrap_or_default();
        let mut pass = std::env::var("NEXUSAI_WIFI_PASSWORD").unwrap_or_default();
        if let Ok(f) = std::env::var("NEXUSAI_WIFI_PASSWORD_FILE") {
            if !f.is_empty() {
                println!("cargo:rerun-if-changed={f}");
                let t = std::fs::read_to_string(&f)
                    .unwrap_or_else(|e| panic!("NEXUSAI_WIFI_PASSWORD_FILE {f}: {e}"));
                pass = t.lines().next().unwrap_or("").to_string();
            }
        }
        let mut blob = Vec::new();
        if !ssid.is_empty() {
            assert!(ssid.len() <= 32, "WIFI_SSID is longer than 32 bytes");
            assert!(
                pass.is_empty() || (8..=128).contains(&pass.len()),
                "WIFI_PASSWORD must be 8-128 characters (empty = open network)"
            );
            blob.push(ssid.len() as u8);
            blob.extend_from_slice(ssid.as_bytes());
            blob.extend_from_slice(pass.as_bytes());
            println!(
                "cargo:warning=Wi-Fi network baked into the image: ssid={ssid:?}, {}. The image now holds a network credential in clear.",
                if pass.is_empty() { "no password" } else { "with its password" }
            );
        } else {
            assert!(pass.is_empty(), "WIFI_PASSWORD given without WIFI_SSID");
        }
        let out = std::path::Path::new(&std::env::var("OUT_DIR").expect("OUT_DIR"))
            .join("wifi_baked.bin");
        std::fs::write(&out, &blob).expect("write wifi_baked.bin");
    }
    // Startup app baked into the image (2026-12-13): `make flash
    // STARTUP_APP=<name>` -> kernel::startup_cli::BAKED.  A name only (the
    // app-name rule), never a command line.
    println!("cargo:rerun-if-env-changed=NEXUSAI_STARTUP_APP");
    println!("cargo:rerun-if-env-changed=NEXUSAI_STARTUP_KEEP");
    if let Ok(v) = std::env::var("NEXUSAI_STARTUP_APP") {
        let v = v.trim();
        if !v.is_empty() {
            let ok = v.len() <= 24
                && v.bytes().all(|b| {
                    b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-'
                });
            assert!(
                ok,
                "NEXUSAI_STARTUP_APP must be an app name (a-z 0-9 - _, at most 24), got {v:?}"
            );
            println!("cargo:rustc-env=NEXUSAI_STARTUP_APP_DEFAULT={v}");
            if std::env::var("NEXUSAI_STARTUP_KEEP").is_ok_and(|k| k.trim() == "1") {
                println!("cargo:rustc-env=NEXUSAI_STARTUP_KEEP_DEFAULT=1");
            }
            println!("cargo:warning=startup app baked into the image: {v}");
        }
    }
    // Device id for management profiles (2026-12-13): `make flash
    // DEVICE_ID=<id>` -> kernel::mdm_svc::BAKED_ID.
    println!("cargo:rerun-if-env-changed=NEXUSAI_DEVICE_ID");
    if let Ok(v) = std::env::var("NEXUSAI_DEVICE_ID") {
        let v = v.trim();
        if !v.is_empty() {
            let ok = v.len() <= 24
                && v.bytes().all(|b| {
                    b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-'
                });
            assert!(
                ok,
                "NEXUSAI_DEVICE_ID must be a-z 0-9 - _, at most 24, got {v:?}"
            );
            println!("cargo:rustc-env=NEXUSAI_DEVICE_ID_DEFAULT={v}");
        }
    }
    // HDMI0 output mode policy (2026-12-17): `make flash HDMI_MODE=auto|max|
    // preferred|<W>x<H>[@<Hz>]` -> hdmi_hotplug_rk3588::MODE_POLICY, applied by
    // the one boot modeset. Checked with the kernel's own parser.
    println!("cargo:rerun-if-env-changed=NEXUSAI_HDMI_MODE");
    if let Ok(v) = std::env::var("NEXUSAI_HDMI_MODE") {
        let v = v.trim();
        if !v.is_empty() {
            assert!(
                edid_modes::parse_policy(v.as_bytes()).is_some(),
                "NEXUSAI_HDMI_MODE must be auto, max, preferred, 1080p, 4k or <W>x<H>[@<Hz>], got {v:?}"
            );
            println!("cargo:rustc-env=NEXUSAI_HDMI_MODE_DEFAULT={v}");
        }
    }
    // 4K-class modes drawn at half size and scaled by the display window
    // (2026-12-18, hdmi_hotplug_rk3588::RENDER_SCALE): OFF by default (a 4K
    // mode is drawn with every pixel); `make flash HDMI_SCALE=1` bakes it on
    // (`hdmi scale off` until reboot).
    println!("cargo:rerun-if-env-changed=NEXUSAI_HDMI_SCALE");
    if let Ok(v) = std::env::var("NEXUSAI_HDMI_SCALE") {
        match v.trim() {
            "" | "0" => {}
            "1" => println!("cargo:rustc-env=NEXUSAI_HDMI_SCALE_ON=1"),
            other => panic!("NEXUSAI_HDMI_SCALE must be 0 or 1, got {other:?}"),
        }
    }
    // Screen follows the HDMI input (2026-12-18): on by default, also at
    // boot; `make flash CAMERA_FOLLOW=0` bakes it off (cli.rs CAMERA_FOLLOW;
    // the console verb is RAM-only and comes too late for the boot switch).
    println!("cargo:rerun-if-env-changed=NEXUSAI_CAMERA_FOLLOW");
    if let Ok(v) = std::env::var("NEXUSAI_CAMERA_FOLLOW") {
        match v.trim() {
            "" | "1" => {}
            "0" => println!("cargo:rustc-env=NEXUSAI_CAMERA_FOLLOW_OFF=1"),
            other => panic!("NEXUSAI_CAMERA_FOLLOW must be 0 or 1, got {other:?}"),
        }
    }
    println!("cargo:rerun-if-env-changed=NEXUSAI_NET_STATIC");
    if let Ok(v) = std::env::var("NEXUSAI_NET_STATIC") {
        let v = v.trim();
        if !v.is_empty() {
            assert!(
                v.contains('/') && v.is_ascii() && !v.contains('\n'),
                "NEXUSAI_NET_STATIC must look like 192.168.50.2/24 [gw a.b.c.d] [dns a.b.c.d], got {v:?}"
            );
            println!("cargo:rustc-env=NEXUSAI_NET_STATIC_DEFAULT={v}");
        }
    }
    // ── Baked server pins / CA anchors (2026-12-06) ──────────────────────
    // NEXUSAI_SERVER_PINS_FILE names a file of `<host> <kind> <sha256 hex>`
    // lines (kind 1 = leaf pin, 3 = CA trust anchor; the pin-file grammar,
    // written by tools/bake_server_pins.py for `make flash SERVER_PINS=…
    // SERVER_ANCHORS=…`).  Board images forget console pins at every reboot
    // (per-boot filesystem key); `server_pin::apply_baked` installs these at
    // boot.  They are public hashes inside the kernel image, so they carry
    // the image's own integrity (verified boot) and need no second
    // signature.  `strict` directives are NOT accepted here: a build input
    // must never switch server authentication off (HIPAA §164.312(e)(1)).
    println!("cargo:rerun-if-env-changed=NEXUSAI_SERVER_PINS_FILE");
    if let Ok(path) = std::env::var("NEXUSAI_SERVER_PINS_FILE") {
        let path = path.trim();
        if !path.is_empty() {
            println!("cargo:rerun-if-changed={path}");
            let text = std::fs::read_to_string(path)
                .unwrap_or_else(|e| panic!("NEXUSAI_SERVER_PINS_FILE {path}: {e}"));
            let mut baked = Vec::new();
            for line in text.lines().map(str::trim) {
                if line.is_empty() || line.starts_with('#') {
                    continue;
                }
                let f: Vec<&str> = line.split_ascii_whitespace().collect();
                // Kind 4 (2026-12-12) = a revoked certificate; its host
                // field is `*` and `*` is the host of nothing else.
                let ok = f.len() == 3
                    && !f[0].is_empty()
                    && f[0].len() <= 253
                    && ((f[1] == "4") == (f[0] == "*"))
                    && (f[0] == "*"
                        || f[0]
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_')))
                    && matches!(f[1], "1" | "3" | "4")
                    && f[2].len() == 64
                    && f[2].bytes().all(|b| b.is_ascii_hexdigit());
                assert!(
                    ok,
                    "NEXUSAI_SERVER_PINS_FILE {path}: bad line {line:?} (want '<host> <1|3> <64 hex>' or '* 4 <64 hex>')"
                );
                println!(
                    "cargo:warning=server-pins: baked {} {} sha256={}",
                    match f[1] {
                        "3" => "CA anchor",
                        "4" => "REVOKED certificate",
                        _ => "leaf pin",
                    },
                    f[0],
                    f[2]
                );
                baked.push(f.join(" "));
            }
            if !baked.is_empty() {
                println!(
                    "cargo:rustc-env=NEXUSAI_SERVER_PINS_BAKED={}",
                    baked.join(";")
                );
            }
        }
    }
    // ── Redundancy group declaration (2026-12-09) ─────────────────────────
    // NEXUSAI_GROUP_DECL_FILE = an NXGR0001 file packed and checked by
    // tools/nxgroup.py (`make ... REDUNDANCY=<redundancy.json>`).  Baked as
    // OUT_DIR/group_decl.bin; empty = no group, and the kernel behaves as a
    // lone device.  The image signature covers it (verified boot), so the
    // kernel does not look for a second signature on a baked declaration.
    println!("cargo:rerun-if-env-changed=NEXUSAI_GROUP_DECL_FILE");
    {
        let out = std::path::Path::new(&std::env::var("OUT_DIR").unwrap()).join("group_decl.bin");
        let bytes = match std::env::var("NEXUSAI_GROUP_DECL_FILE") {
            Ok(p) if !p.trim().is_empty() => {
                let p = p.trim();
                println!("cargo:rerun-if-changed={p}");
                let b =
                    std::fs::read(p).unwrap_or_else(|e| panic!("NEXUSAI_GROUP_DECL_FILE {p}: {e}"));
                assert!(
                    b.starts_with(b"NXGR0001"),
                    "NEXUSAI_GROUP_DECL_FILE {p}: not an NXGR0001 file (pack it with tools/nxgroup.py)"
                );
                println!(
                    "cargo:warning=redundancy group: baked {p} ({} bytes)",
                    b.len()
                );
                b
            }
            _ => Vec::new(),
        };
        std::fs::write(&out, bytes).expect("write group_decl.bin");
    }
    // ── USB gadget build gate (2026-11-16, USB MTP plan 3 Task 5, ruling R4) ─
    // The DWC3 OTG0 device-mode driver (`drivers::usb_dwc3_gadget`) is
    // compiled with `usb-mtp` + `board-orangepi-5b` but `StartGadget` stays
    // a no-op unless the image is built with NEXUSAI_USB_GADGET=1: the
    // gadget must not run on silicon before board gate G2 signs it off.
    // Removing this gate is the post-G2 follow-up commit.
    println!("cargo:rerun-if-env-changed=NEXUSAI_USB_GADGET");
    if std::env::var("NEXUSAI_USB_GADGET").as_deref() == Ok("1") {
        println!("cargo:rustc-env=NEXUSAI_USB_GADGET_ENABLED=1");
    }
    // ── NPU IOMMU build kill switch (2026-11-01, UCF SBX-002) ───────────────
    // Isolation is ON by default (Cargo feature `iommu`, default-on);
    // NEXUSAI_IOMMU=0 compiles it off for bring-up without touching the
    // feature set.  Mapped to a rustc env read by
    // drivers::rknpu::isolation::BUILD_ENABLED; the kernel audits the
    // resulting bypass once (ConfigChange `npu_iommu`, code 0x04).
    println!("cargo:rerun-if-env-changed=NEXUSAI_IOMMU");
    if std::env::var("NEXUSAI_IOMMU").as_deref() == Ok("0") {
        println!("cargo:rustc-env=NEXUSAI_IOMMU_BUILD_OFF=1");
    }
    // ── Wall-clock floor (UCF TIME-001) ─────────────────────────────────────
    // The commit time of HEAD is the earliest instant this image can
    // legitimately observe; kernel::wallclock::BUILD_FLOOR_UNIX rejects any
    // RTC/NTP/manual value before it (gap review platform-boot-time-power-v03:
    // the old 2020..2050 window let a spoofed first sync pick any date).
    // SOURCE_DATE_EPOCH wins for reproducible builds.
    println!("cargo:rerun-if-env-changed=SOURCE_DATE_EPOCH");
    let build_epoch = std::env::var("SOURCE_DATE_EPOCH")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| s.parse::<u64>().is_ok())
        .or_else(|| {
            std::process::Command::new("git")
                .args(["log", "-1", "--format=%ct"])
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                .filter(|s| s.parse::<u64>().is_ok())
        })
        .unwrap_or_else(|| "1790640000".to_string());
    println!("cargo:rustc-env=NEXUSAI_BUILD_EPOCH={build_epoch}");

    // ── Board local-LLM disk-blob LBA ─────────────────────────────────────────
    // Baked so the kernel's boot-time config seeding registers the local model
    // at the SAME LBA the SD image tool writes it (`make image-orangepi-5b-llm`
    // passes `ORANGEPI5B_LLM_LBA` through as this env), so the image and the
    // in-kernel seeded config can never drift.  Default 262144 sectors
    // (128 MiB) clears a large kernel region on the shared boot microSD.
    println!("cargo:rerun-if-env-changed=NEXUSAI_LLM_DISK_BLOB_LBA");
    let llm_disk_blob_lba = build_support::lba_trimmed_u64_or(
        std::env::var("NEXUSAI_LLM_DISK_BLOB_LBA").ok().as_deref(),
        "262144",
    );
    println!("cargo:rustc-env=NEXUSAI_LLM_DISK_BLOB_LBA={llm_disk_blob_lba}");
    // Planner-slot blob LBA — same contract as the primary above: one value
    // threaded into BOTH the image tool and the in-kernel boot seeding so
    // they can never drift.  Default matches ORANGEPI5B_PLANNER_LBA.
    println!("cargo:rerun-if-env-changed=NEXUSAI_LLM_PLANNER_BLOB_LBA");
    let llm_planner_blob_lba = build_support::lba_digits_or(
        std::env::var("NEXUSAI_LLM_PLANNER_BLOB_LBA")
            .ok()
            .as_deref(),
        "6291456",
    );
    println!("cargo:rustc-env=NEXUSAI_LLM_PLANNER_BLOB_LBA={llm_planner_blob_lba}");

    // Optional MoE slot (2026-11-06, image-orangepi-5b-moe): empty default =
    // no MoE slot seeded.  Same one-value-two-consumers contract as the
    // primary/planner LBAs.
    println!("cargo:rerun-if-env-changed=NEXUSAI_LLM_MOE_BLOB_LBA");
    let llm_moe_blob_lba = std::env::var("NEXUSAI_LLM_MOE_BLOB_LBA").unwrap_or_default();
    if !llm_moe_blob_lba.is_empty() {
        // Reuse the digit validator so a malformed LBA fails the BUILD, not
        // the boot (same contract as the primary/planner LBAs).
        let _ = build_support::lba_digits_or(Some(llm_moe_blob_lba.as_str()), "0");
    }
    println!("cargo:rustc-env=NEXUSAI_LLM_MOE_BLOB_LBA={llm_moe_blob_lba}");

    // Extra MoE quant slots (2026-11-11, image-orangepi-5b-moe*): slot 3 =
    // Q3S, slot 4 = Q4 when the image build stages those packs — same
    // empty-default contract as the MoE slot.
    // CODER slot (2026-11-29): a second dense pack the board loads into the
    // parked coder slot for script / GUI synthesis.  Empty = no coder slot.
    for name in [
        "NEXUSAI_LLM_MOE2_BLOB_LBA",
        "NEXUSAI_LLM_MOE3_BLOB_LBA",
        "NEXUSAI_LLM_CODER_BLOB_LBA",
        // Qwen3-4B slot (2026-12-19): Orange Pi 5 Plus full image only.
        "NEXUSAI_LLM_QWEN3_BLOB_LBA",
        // BitNet 2B slot (2026-12-23): Orange Pi 5 Plus full image only.
        "NEXUSAI_LLM_BITNET_BLOB_LBA",
    ] {
        println!("cargo:rerun-if-env-changed={name}");
        let v = std::env::var(name).unwrap_or_default();
        if !v.is_empty() {
            let _ = build_support::lba_digits_or(Some(v.as_str()), "0");
        }
        println!("cargo:rustc-env={name}={v}");
    }

    // Boot primary-slot selection (2026-11-06): "2" boots the unified MoE
    // image straight into the OLMoE slot; default "0" = dense primary.
    println!("cargo:rerun-if-env-changed=NEXUSAI_LLM_BOOT_CTX");
    if let Ok(v) = std::env::var("NEXUSAI_LLM_BOOT_CTX") {
        println!("cargo:rustc-env=NEXUSAI_LLM_BOOT_CTX={v}");
    }
    println!("cargo:rerun-if-env-changed=NEXUSAI_LLM_PRIMARY_SLOT");
    if let Ok(v) = std::env::var("NEXUSAI_LLM_PRIMARY_SLOT") {
        println!("cargo:rustc-env=NEXUSAI_LLM_PRIMARY_SLOT={v}");
    }

    // ── TTS voice-pack disk-blob LBA ──────────────────────────────────────────
    // Same convention as the LLM disk-blob above (`tts_engine.rs` mirrors
    // `llm_engine.rs`'s loader), at a different default LBA so the two blobs
    // never collide on a shared boot microSD: default 2097152 sectors (1 GiB)
    // is well clear of the LLM blob's default at 262144 sectors (128 MiB) —
    // Piper voice packs are tens of MB, so 1 GiB - 128 MiB of headroom is
    // ample. `make stage-tts-blob` / `tools/append_pack_to_image.py --magic
    // NXTTSPK1BLOB` write the blob here.
    // Microphone master switch production default (2026-12-02), read with
    // option_env! in speech_policy.rs; "1" = on, anything else = off.
    println!("cargo:rerun-if-env-changed=NEXUSAI_SPEECH_AMBIENT_DEFAULT");
    println!("cargo:rerun-if-env-changed=NEXUSAI_TTS_DISK_BLOB_LBA");
    let tts_disk_blob_lba = build_support::lba_trimmed_u64_or(
        std::env::var("NEXUSAI_TTS_DISK_BLOB_LBA").ok().as_deref(),
        "2097152",
    );
    println!("cargo:rustc-env=NEXUSAI_TTS_DISK_BLOB_LBA={tts_disk_blob_lba}");

    // Optional Whisper disk blob. Empty disables lazy loading; board image
    // recipes bake the same LBA they pass to append_pack_to_image.py.
    println!("cargo:rerun-if-env-changed=NEXUSAI_STT_DISK_BLOB_LBA");
    let stt_disk_blob_lba = build_support::lba_trimmed_u64_or(
        std::env::var("NEXUSAI_STT_DISK_BLOB_LBA").ok().as_deref(),
        "",
    );
    println!("cargo:rustc-env=NEXUSAI_STT_DISK_BLOB_LBA={stt_disk_blob_lba}");

    // ── OTA-5b probation window overrides (seconds -> ms) ────────────────────
    // `ota_probation.rs` defaults to a 120 s stable window / 600 s deadline;
    // these let a QEMU scenario (OTA-8) shrink both to exercise the health
    // gate and deadline-reject path without waiting real wall-clock minutes.
    // Consumed via `option_env!()`, so an unset var keeps the hard-coded
    // default rather than baking in an empty string.
    println!("cargo:rerun-if-env-changed=NEXUSAI_OTA_PROBATION_STABLE_S");
    if let Ok(v) = std::env::var("NEXUSAI_OTA_PROBATION_STABLE_S") {
        println!("cargo:rustc-env=NEXUSAI_OTA_PROBATION_STABLE_S={v}");
    }
    println!("cargo:rerun-if-env-changed=NEXUSAI_OTA_PROBATION_DEADLINE_S");
    if let Ok(v) = std::env::var("NEXUSAI_OTA_PROBATION_DEADLINE_S") {
        println!("cargo:rustc-env=NEXUSAI_OTA_PROBATION_DEADLINE_S={v}");
    }

    // ── OTA-5 test-hooks / board guard ────────────────────────────────────────
    // `ota-test-hooks` adds console verbs that force a health criterion to
    // fail or halt probation mid-flow — never acceptable in a shipped board
    // image (same IEC 62304 §5.5 test-code-segregation rule as
    // `fault-injection`). Refuse the combination unless `ota-rehearsal`
    // (OTA-15's escape hatch, not yet implemented beyond this guard) is also
    // set, so a future board-rehearsal harness can still opt in deliberately.
    #[cfg(feature = "ota-test-hooks")]
    {
        #[cfg(any(
            feature = "board-orangepi-5b",
            feature = "board-orangepi-ai-station",
            feature = "board-orangepi-5-ultra",
            feature = "board-orangepi-5-plus",
            feature = "board-raspberry-pi",
            feature = "board-arduino-ventuno-q",
            feature = "board-ti-am62x"
        ))]
        #[cfg(not(feature = "ota-rehearsal"))]
        panic!(
            "ota-test-hooks is a QEMU/host-test-only feature and must never ship in a board \
             image; it was enabled together with a board-* feature without ota-rehearsal \
             (OTA-15's escape hatch) also set. Remove ota-test-hooks from this build, or set \
             ota-rehearsal if this is a deliberate rehearsal build."
        );
    }

    if std::env::var("CARGO_FEATURE_SOC_RK3588").is_ok() {
        for (var_name, value) in [
            ("NEXUSAI_LLM_DISK_BLOB_LBA", llm_disk_blob_lba),
            ("NEXUSAI_LLM_PLANNER_BLOB_LBA", llm_planner_blob_lba),
            ("NEXUSAI_TTS_DISK_BLOB_LBA", tts_disk_blob_lba),
            ("NEXUSAI_STT_DISK_BLOB_LBA", stt_disk_blob_lba),
            ("NEXUSAI_LLM_MOE_BLOB_LBA", llm_moe_blob_lba.clone()),
            (
                "NEXUSAI_LLM_CODER_BLOB_LBA",
                std::env::var("NEXUSAI_LLM_CODER_BLOB_LBA").unwrap_or_default(),
            ),
        ] {
            let lba: u64 = value.parse().unwrap_or(0);
            assert!(
                lba == 0 || lba >= BUILD_RS_OTA_WINDOW_HI_LBA,
                "build.rs: {var_name}={lba} falls inside the A/B OTA window \
                 (LBA 16382..{BUILD_RS_OTA_WINDOW_HI_LBA}) on a soc-rk3588 build. \
                 A doorbell-driven OTA write would corrupt this blob. Choose an \
                 LBA at or past {BUILD_RS_OTA_WINDOW_HI_LBA}, or past \
                 fs::FS_SD_BASE_LBA (4 GiB) if it must also clear the microSD's \
                 EFS2 region."
            );
        }
    }

    // ── Role public keys (KEYS-4/KEYS-6, 2026-09-29 gap review
    // [security-crypto-trust-02]) ──────────────────────────────────────────
    // Pass-through ONLY: each env var holds 64 hex chars (an Ed25519 PUBLIC
    // key) that main.rs provisions into exactly one KeyRole slot of the
    // trusted-key registry before lock_registry().  DEV/TEST path — production
    // values arrive via the RFC 0002 Phase 5 OTP ceremony (ROT workstream).
    // No key value is ever written into source or a committed file; a build
    // without the env keeps that slot all-zero (fail closed).  Malformed
    // values are dropped here (with a warning) so option_env! stays None.
    //   NEXUSAI_OTA_TRUSTED_PUBKEY  → 0xD604 OtaVerify
    //   NEXUSAI_PIN_VERIFY_PUBKEY   → 0xD605 PinManifestVerify
    //   NEXUSAI_SSH_ADMIN_PUBKEY    → 0xD606 SshAdminPubkey
    //   NEXUSAI_CONF_VERIFY_PUBKEY  → 0xD607 ConfigVerify
    //   NEXUSAI_MIOT_CA_PUBKEY      → 0xD608 MiotCaVerify
    //   NEXUSAI_MGMT_VERIFY_PUBKEY  → 0xD609 ManagementVerify
    //   NEXUSAI_MGMT_NEXT_PUBKEY    → 0xD60A ManagementVerifyNext
    for name in [
        "NEXUSAI_OTA_TRUSTED_PUBKEY",
        "NEXUSAI_PIN_VERIFY_PUBKEY",
        "NEXUSAI_SSH_ADMIN_PUBKEY",
        "NEXUSAI_CONF_VERIFY_PUBKEY",
        "NEXUSAI_MIOT_CA_PUBKEY",
        "NEXUSAI_MGMT_VERIFY_PUBKEY",
        "NEXUSAI_MGMT_NEXT_PUBKEY",
    ] {
        println!("cargo:rerun-if-env-changed={name}");
        if let Ok(key) = std::env::var(name) {
            // Host-tested rule (build_support, CI gap plan Task 2).
            match build_support::validate_ota_pubkey_hex(&key) {
                build_support::PubkeyHex::Accepted(hex) => {
                    println!("cargo:rustc-env={name}={hex}");
                }
                build_support::PubkeyHex::Rejected { trimmed_len } => {
                    println!(
                        "cargo:warning={name} ignored: expected 64 hex chars, got {trimmed_len}"
                    );
                }
            }
        }
    }

    // ── GMAC1 MAC override (KEYS-13, [platform-boot-time-power-16]) ───────────
    // Optional operator-assigned address for the Orange Pi 5B RJ45; must be
    // aa:bb:cc:dd:ee:ff with the I/G (multicast) bit clear.
    println!("cargo:rerun-if-env-changed=NEXUSAI_GMAC_MAC");
    if let Ok(mac) = std::env::var("NEXUSAI_GMAC_MAC") {
        let mac = mac.trim().to_ascii_lowercase();
        let parts: Vec<&str> = mac.split(':').collect();
        let well_formed = parts.len() == 6
            && parts
                .iter()
                .all(|p| p.len() == 2 && p.bytes().all(|b| b.is_ascii_hexdigit()));
        let unicast = well_formed && u8::from_str_radix(parts[0], 16).is_ok_and(|b| b & 0x01 == 0);
        if unicast {
            println!("cargo:rustc-env=NEXUSAI_GMAC_MAC={mac}");
        } else {
            println!("cargo:warning=NEXUSAI_GMAC_MAC ignored: need a unicast aa:bb:cc:dd:ee:ff");
        }
    }

    // ── ENT (gap review 2026-09-29): entropy gate + RK3588 TRNG build knobs ──
    // NEXUSAI_ENTROPY_GATE=warn lets a DEV image boot without a healthy
    // hardware entropy source (the kernel then reports `SEC hipaa=no`);
    // unset or "halt" keeps the fail-closed default.  NEXUSAI_RK3588_TRNG=off
    // skips the TRNG probe (board bring-up bisect only).  Release images must
    // leave both unset (see plan handoff to CI/SUPPLY).  Only exact values
    // pass through.  Controls: SOC2 CC7.1, ISO 27001 A.8.24,
    // IEC 81001-5-1 §5.4.5.
    for (name, allowed) in [
        ("NEXUSAI_ENTROPY_GATE", ["warn", "halt"]),
        ("NEXUSAI_RK3588_TRNG", ["off", "on"]),
    ] {
        println!("cargo:rerun-if-env-changed={name}");
        if let Ok(v) = std::env::var(name) {
            let v = v.trim().to_ascii_lowercase();
            if allowed.contains(&v.as_str()) {
                println!("cargo:rustc-env={name}={v}");
            } else {
                println!("cargo:warning={name} ignored: expected one of {allowed:?}, got {v:?}");
            }
        }
    }

    // ── Branding generation (always runs) ─────────────────────────────────────
    generate_branding(&out_dir);
    // ── Embedded raw demo clip (2026-09-29, CI gap plan Task 2) ──────────────
    // Generated instead of read from assets/: assets/video_raw.bin was
    // gitignored (`*.bin`), so src/main.rs and src/kernel/video.rs could not
    // compile on any clean clone.  Bytes are identical (sha256 pinned by
    // kernel_unit_tests::build_support_tests).
    println!("cargo:rerun-if-changed=build_support/pure.rs");
    std::fs::write(
        out_dir.join("video_raw.bin"),
        build_support::raw_demo_video(),
    )
    .unwrap_or_else(|e| panic!("cannot write $OUT_DIR/video_raw.bin: {e}"));

    // ── RKNPU2 matvec regcmd blob bundling (always runs) ──────────────────────
    // Scans `assets/rknpu_matvec/*.rknnblob`, emits
    // `$OUT_DIR/rknpu2_matvec_blobs.rs` with a `RKNPU2_MATVEC_BLOBS`
    // static slice that `src/drivers/npu.rs::lookup_rknpu2_matvec_regcmd`
    // includes via `include!`.  When the directory is missing or empty
    // (the default), the generated file is an empty slice — NPU
    // dispatch falls through to CPU silently.  Blobs are produced by
    // running `tools/rknpu_compile_matvec.py` on a host with
    // rknn-toolkit2 installed; see docs/architecture/rknpu-llm-
    // offload.md for the activation pipeline.
    generate_rknpu2_matvec_blobs(&out_dir);
    generate_rknpu2_multitask_blobs(&out_dir);

    // ── RKNPU2 conv2d regcmd blob bundling (always runs) ──────────────────────
    // Parallel registry to the matvec one: scans `assets/rknpu_conv/*.rknnblob`
    // (direct-conv KxK int8 blobs from `tools/rknpu_int8_gen --conv2d`), emits
    // `$OUT_DIR/rknpu2_conv_blobs.rs` with `RKNPU2_CONV_BLOBS` for
    // `src/drivers/npu.rs::npu_conv2d_selftest`.  Empty dir => empty slice,
    // the selftest reports SKIPPED.
    generate_rknpu2_conv_blobs(&out_dir);

    // ── Mali-G610 CSF firmware + Valhall shader blob staging ─────────────────
    // Scans `assets/mali/mali_csffw.bin` and `assets/mali/shaders/*.valhallblob`,
    // emits `$OUT_DIR/mali_blobs.rs` with `csf_firmware()`/`shader(name)`/`is_stub()`.
    // When the real firmware is absent (default) or `mali-stub-blobs` is set,
    // a 4-byte sentinel is emitted and `is_stub()` returns true — the runtime
    // guard in the CSF dispatcher refuses to submit jobs until real firmware lands.
    generate_mali_blobs(&out_dir);

    // ── RTL8852BE Wi-Fi firmware (2026-12-16) ───────────────────────────────
    // `make stage-rtw8852b-fw` puts linux-firmware rtw89/rtw8852b_fw-2.bin in
    // .state/ (sha256-pinned, never committed); embedded only when present
    // and only for the wifi-rtl8852be feature.
    generate_rtw8852b_blob(&out_dir);
    generate_rtl_bt_blob(&out_dir);

    // ── Agentic seed bundle (tools/skills/prompts/router.json) ───────────────
    // Packs .agents/nexusai into $OUT_DIR/agentic_seed.bin for
    // src/kernel/agentic_seed.rs to embed; fails the build on any manifest
    // validation error (see tools/build_agentic_bundle.py).
    generate_agentic_seed(&out_dir);

    // ── Embedded font packs (2026-11-28, feature `fonts-embedded`) ──────────
    // Emits $OUT_DIR/embedded_fonts.rs for src/kernel/font_lib.rs.  Empty
    // when the feature is off or the packs were never built.
    generate_embedded_fonts(&out_dir);

    // ── Example apps on the card (2026-12-12, feature `example-apps`) ───────
    // Emits $OUT_DIR/example_apps.rs for src/kernel/example_apps.rs.  Empty
    // tables when the feature is off.
    generate_example_apps(&out_dir);

    // ── Precomputed handbook RAG index (2026-10-26) ──────────────────────────
    // Chunks + embeds the compiled-in handbook corpus with the pure
    // rag_chunker core and writes $OUT_DIR/handbook_index.bin for
    // src/kernel/handbook.rs (`HANDBOOK_INDEX_BLOB`), replacing the per-boot
    // chunk/embed pass with a bulk load.
    generate_handbook_index(&out_dir);

    // ── Board-specific linker script selection ────────────────────────────────
    // For RK3588 boards, use linker_rk3588.ld (DRAM @ 0x0048_0000).
    // For all other targets (QEMU virt, RPi, Ventuno Q, TI AM62x), use
    // linker.ld (0x4008_0000).
    // Keyed on soc-rk3588 (real silicon) since 2026-10-28 — display-native-
    // rk3588* no longer imply soc-rk3588, so the QEMU test-vga-cli-rk3588
    // build keeps the QEMU link address (an RK3588-linked ELF under QEMU
    // virt lands at 0x0048_0000, which is not RAM there: serial-silent
    // no-boot).
    let manifest_dir_str = std::env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| ".".to_string());
    let is_rk3588 = std::env::var("CARGO_FEATURE_SOC_RK3588").is_ok()
        || std::env::var("CARGO_FEATURE_BOARD_ORANGEPI_AI_STATION").is_ok()
        || std::env::var("CARGO_FEATURE_BOARD_ORANGEPI_5_ULTRA").is_ok();
    let ld_script = if is_rk3588 {
        "linker_rk3588.ld"
    } else {
        "linker.ld"
    };
    // Only pass the linker script on bare-metal targets; macOS/Linux host
    // targets (used for `cargo test-host`) use the system linker which does
    // not understand the GNU ld -T flag.
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os == "none" {
        println!("cargo:rustc-link-arg=-T{manifest_dir_str}/{ld_script}");
        println!("cargo:rerun-if-changed={ld_script}");
    }
    // Host builds of the kernel bin exist only because cargo builds a
    // package's bins for every integration test (tests/*.rs); that binary is
    // a `fn main() {}` stub that is never executed.  GNU ld on the arm64
    // Linux CI runners would reject its unresolved bare-metal symbols
    // (__bss_start, __heap_start, nexusai_micropython_*), which ld64 on macOS
    // dead-strips.  Scope: bin targets only — test binaries still fail on
    // any unresolved symbol (2026-09-29, CI gap plan Task 5).
    if target_os == "linux" {
        println!("cargo:rustc-link-arg-bins=-Wl,--unresolved-symbols=ignore-all");
    }

    // ── MicroPython build (feature-gated) ─────────────────────────────────────
    // Only act when the feature is requested.
    if std::env::var("CARGO_FEATURE_MICROPYTHON").is_err() {
        return;
    }

    // Skip the micropython build when targeting the host OS (e.g. for running
    // host-side unit tests).  The kernel test harness is self-contained and
    // does not exercise MicroPython integration.
    let target = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target != "none" {
        return;
    }

    let manifest_dir =
        PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR not set"));

    let mp_root = manifest_dir.join("third_party/micropython");
    let mpy_cross_dir = mp_root.join("mpy-cross");
    let mpy_cross = mpy_cross_dir.join("build/mpy-cross");
    let build_dir = out_dir.join("micropython_build");
    let port_dir = manifest_dir.join("micropython_port");
    let lib_path = build_dir.join("libmicropython.a");

    // ── Submodule check ───────────────────────────────────────────────────────
    if !mp_root.join("py/obj.h").exists() {
        eprintln!(
            "\n\nMicroPython source not found at third_party/micropython.\n\
             Fetch the pinned tree (upstream v1.22.2 + NexusAI port patch):\n\n\
             \tbash scripts/fetch_micropython.sh\n\n\
             The pin lives in tools/third_party/micropython.pin.\n\n"
        );

        std::process::exit(1);
    }

    // ── Build ─────────────────────────────────────────────────────────────────
    std::fs::create_dir_all(&build_dir).expect("Failed to create build dir");

    let status = Command::new("make")
        .current_dir(&mpy_cross_dir)
        .arg("CWARN=-Wall -Wextra -Wno-unused-parameter -Wpointer-arith -Wno-error")
        .arg("CFLAGS_EXTRA=-Wno-gnu-folding-constant")
        .status()
        .expect("Failed to run `make` for MicroPython mpy-cross. Is `make` in PATH?");

    if !status.success() {
        eprintln!(
            "\n\nMicroPython mpy-cross build failed.\n\
             This host tool must be built outside the AArch64 port BUILD dir.\n\
             Check that the following are installed:\n\
             	• clang                     (macOS: ships with Xcode CLT)\n\
             	• Python 3                  (macOS: brew install python3)\n\
             	• make\n\n"
        );
        std::process::exit(1);
    }

    let status = Command::new("make")
        .current_dir(&port_dir)
        .arg(format!("MP_ROOT={}", mp_root.display()))
        .arg(format!("MPY_LIB_DIR={}", mp_root.display()))
        .arg(format!("MICROPY_MPYCROSS={}", mpy_cross.display()))
        .arg("MICROPY_MPYCROSS_DEPENDENCY=")
        .arg(format!("BUILD={}", build_dir.display()))
        .arg("lib")
        .status()
        .expect("Failed to run `make` for MicroPython port. Is `make` in PATH?");

    if !status.success() {
        eprintln!(
            "\n\nMicroPython port build failed.\n\
             Check that the following are installed:\n\
             \t• clang with AArch64 support  (macOS: ships with Xcode CLT)\n\
             \t• Python 3                     (macOS: brew install python3)\n\
             \t• make\n\n"
        );
        std::process::exit(1);
    }

    if !lib_path.exists() {
        eprintln!(
            "\nerror[build]: Build succeeded but libmicropython.a not found at {}\n",
            lib_path.display()
        );
        std::process::exit(1);
    }

    // ── Link directives ───────────────────────────────────────────────────────
    println!("cargo:rustc-link-search=native={}", build_dir.display());
    println!("cargo:rustc-link-lib=static=micropython");

    // Re-run if any port source file changes. Watching the directory alone can
    // miss content-only edits in nested embedded Python modules such as cv2.py.
    emit_rerun_if_changed_recursive(&port_dir);
    // Also watch the vendored MicroPython core (py/) so edits to qstr.c,
    // lexer.c, parse.c, etc. actually trigger a `make` rebuild of
    // libmicropython.a.  Previously only nlr.c was watched, so any other
    // core-C fix silently did NOT recompile on a normal `cargo build` /
    // `make run` — it linked a stale archive.
    emit_rerun_if_changed_recursive(&mp_root.join("py"));
    println!("cargo:rerun-if-changed=third_party/micropython/py/nlr.c");
    println!("cargo:rerun-if-changed=third_party/micropython/.git/HEAD");
}

/// Walks `dir` recursively and emits one `cargo:rerun-if-changed=<path>` per
/// regular file. Cargo does not reliably recurse into a directory named by a
/// single `rerun-if-changed=<dir>` line across all cargo/OS versions, so the
/// agentic seed (`.agents/nexusai`) is watched file-by-file as well as by its
/// directory, matching the belt-and-suspenders pattern already used for the
/// `MicroPython` tree (`emit_rerun_if_changed_recursive`).
fn emit_rerun_if_changed_files(dir: &Path) {
    let Ok(read) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in read.flatten() {
        let path = entry.path();
        if path.is_dir() {
            emit_rerun_if_changed_files(&path);
        } else {
            println!("cargo:rerun-if-changed={}", path.display());
        }
    }
}

/// A regular file that is not reached through a symbolic link.
fn is_plain_file(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file())
}

/// Example apps ship INSIDE the kernel image (feature `example-apps`,
/// 2026-12-12; owner: "implement in place"): the board images stage no file
/// tree and default to a per-boot FS key, so nothing pushed to `/sandbox` or
/// `/opt/nxapps` is there after a flash.  `kernel::example_apps::boot_seed`
/// writes each one where it is absent.
///
/// - Python apps: every `examples/nxtools/<name>/main.py` (tracked sources).
/// - Wasm apps: `target/nxapps/<name>.wasm` for a fixed list, the Rust
///   `hello` (`make app-build`, else the crate's own build output) and the
///   Rattle examples (`make rattle-examples`).  They are untracked build
///   products, so the build SAYS what it embedded (sha256) and what it did
///   not find - the same contract as the font packs (SOC 2 CC8.1).
fn generate_example_apps(out_dir: &Path) {
    use sha2::Digest as _;

    let manifest_dir =
        PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| ".".into()));
    let enabled = std::env::var_os("CARGO_FEATURE_EXAMPLE_APPS").is_some();
    let mut generated = String::from(
        "// @generated by build.rs (generate_example_apps).\n\
         pub static PY_APPS: &[(&str, &[u8])] = &[\n",
    );
    // Vendor apps (2026-12-21): NEXUSAI_VENDOR_APPS_DIR holds one folder per
    // app, same shape as examples/nxtools, embedded beside the examples.
    println!("cargo:rerun-if-env-changed=NEXUSAI_VENDOR_APPS_DIR");
    let mut app_dirs = vec![manifest_dir.join("examples/nxtools")];
    if let Some(dir) = parse_env_string("NEXUSAI_VENDOR_APPS_DIR") {
        app_dirs.push(manifest_dir.join(dir));
    }
    let mut names: Vec<(String, PathBuf)> = Vec::new();
    for tools_dir in &app_dirs {
        println!("cargo:rerun-if-changed={}", tools_dir.display());
        let Ok(entries) = std::fs::read_dir(tools_dir) else {
            continue;
        };
        for entry in entries.flatten().filter(|_| enabled) {
            let name = entry.file_name().to_string_lossy().into_owned();
            // EFS2 path components are 32 bytes; the app model caps names
            // at 24 like the agentic data.
            let ok = !name.is_empty()
                && name.len() <= 24
                && name
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
            // A link would embed a file from elsewhere on the build machine.
            if ok && !entry.path().is_symlink() && is_plain_file(&entry.path().join("main.py")) {
                assert!(
                    names.iter().all(|(n, _)| *n != name),
                    "vendor app {name} has the name of an example app"
                );
                names.push((name, entry.path()));
            }
        }
    }
    names.sort();
    for (name, dir) in &names {
        let path = dir.join("main.py");
        println!("cargo:rerun-if-changed={}", path.display());
        generated.push_str(&format!(
            "    ({name:?}, include_bytes!({:?})),\n",
            path.display().to_string()
        ));
    }
    // Data files an example ships next to its main.py (2026-12-19: the
    // stand-in models of hdmi-detect-gui).  Only `*.nxg`, small ones: they
    // sit in the kernel image.  And `detect.args`, the detector arguments
    // the console verb `detect app <name>` starts the app with.
    generated.push_str("];\npub static PY_DATA: &[(&str, &str, &[u8])] = &[\n");
    for (name, dir) in &names {
        let mut files: Vec<String> = Vec::new();
        // The modules of an app with `main` lines (2026-12-29), and what they
        // import: every `.py` of the folder itself.
        let profile = std::fs::read_to_string(dir.join(app_profile::FILE)).unwrap_or_default();
        let mains: Vec<&str> = app_profile::parse(&profile, name)
            .map(|p| p.mains.iter().flatten().map(|m| m.module).collect())
            .unwrap_or_default();
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                let file = entry.file_name().to_string_lossy().into_owned();
                let code = !mains.is_empty()
                    && file != "main.py"
                    && Path::new(&file).extension().is_some_and(|e| e == "py");
                let small = entry.metadata().is_ok_and(|m| m.len() <= 256 * 1024);
                if file == app_profile::FILE {
                    // A mistake here would show only on the finished device.
                    let text = std::fs::read_to_string(entry.path()).unwrap_or_default();
                    if let Err(bad) = app_profile::parse(&text, name) {
                        panic!("app {name}: app.profile line {}: {}", bad.line, bad.why);
                    }
                }
                if (code
                    || file.ends_with(".nxg")
                    || file == "detect.args"
                    || file == app_profile::FILE)
                    && file.len() <= 32
                    && small
                    && is_plain_file(&entry.path())
                {
                    files.push(file);
                }
            }
        }
        files.sort();
        for module in mains {
            assert!(
                files.contains(&format!("{module}.py")),
                "app {name}: app.profile: main {module}: no {module}.py of at most 256 KiB"
            );
        }
        for file in files {
            let path = dir.join(&file);
            println!("cargo:rerun-if-changed={}", path.display());
            generated.push_str(&format!(
                "    ({name:?}, {file:?}, include_bytes!({:?})),\n",
                path.display().to_string()
            ));
        }
    }
    generated.push_str("];\npub static WASM_APPS: &[(&str, &[u8])] = &[\n");
    // Fixed names, so nothing else that lies in target/nxapps gets in.  The
    // Rattle examples (2026-12-22) need Docker to build: one that is not
    // there is left out and named in the note.
    let mut wasm_note: Vec<String> = Vec::new();
    for name in [
        "hello", "tally", "speed", "guess", "notes", "readings", "peak",
    ] {
        let mut candidates = vec![manifest_dir.join(format!("target/nxapps/{name}.wasm"))];
        if name == "hello" {
            candidates.push(
                manifest_dir.join("examples/nxapps/hello/target/wasm32-wasip1/release/hello.wasm"),
            );
        }
        for path in &candidates {
            println!("cargo:rerun-if-changed={}", path.display());
        }
        if !enabled {
            continue;
        }
        let found = candidates
            .iter()
            .filter(|p| is_plain_file(p))
            .find_map(|p| std::fs::read(p).ok().map(|bytes| (p, bytes)));
        let Some((path, bytes)) = found else {
            wasm_note.push(format!("{name} not built"));
            continue;
        };
        let digest = sha2::Sha256::digest(&bytes);
        let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
        wasm_note.push(format!("{name}.wasm sha256 {hex}"));
        let _ = std::fmt::Write::write_fmt(
            &mut generated,
            format_args!(
                "    ({name:?}, include_bytes!({:?})),\n",
                path.display().to_string()
            ),
        );
    }
    let wasm_note = wasm_note.join(", ");
    // The table the Rattle example `readings` reads.
    generated.push_str("];\npub static WASM_DATA: &[(&str, &str, &[u8])] = &[\n");
    let table = manifest_dir.join("examples/rattleapps/readings/readings.csv");
    println!("cargo:rerun-if-changed={}", table.display());
    if enabled && is_plain_file(&table) {
        let path = format!("{:?}", table.display().to_string());
        generated.push_str("    (\"readings\", \"readings.csv\", include_bytes!(");
        generated.push_str(&path);
        generated.push_str(")),\n");
    }
    generated.push_str("];\n");
    std::fs::write(out_dir.join("example_apps.rs"), generated).expect("write example_apps.rs");
    if enabled {
        println!(
            "cargo:warning=example apps embedded: {} Python ({}), Wasm: {wasm_note}",
            names.len(),
            names
                .iter()
                .map(|(n, _)| n.as_str())
                .collect::<Vec<_>>()
                .join(" ")
        );
    }
}

/// The default font family ships INSIDE the kernel image (see the
/// `fonts-embedded` note in Cargo.toml): the board images stage no file tree.
/// The packs are host-built data (`make font-packs` -> .state/fonts, or
/// $`NEXUSAI_FONT_PACK_DIR`), not tracked sources, so an absent file is not an
/// error — the table is then empty and the GUI keeps the builtin font.  The
/// kernel validates each embedded pack at boot (`font_lib::init`).
///
/// Provenance (final review 2026-11-28; SOC 2 CC8.1, SBOM): the packs are
/// untracked build inputs whose bytes depend on the host `FreeType`, so the
/// build SAYS what it embedded — one `cargo:warning` with the SHA-256 over
/// the embedded packs, or that nothing was embedded — and a release build
/// pins it with `NEXUSAI_FONT_PACKS_SHA256` (mismatch fails the build), the
/// same contract as `AGENTIC_SEED_SHA256`.  The OFL requires the licence to
/// travel with the font, so the Inter licence text is embedded alongside
/// (`font license inter` prints it on the device).
fn generate_embedded_fonts(out_dir: &Path) {
    use sha2::Digest as _;

    const EMBEDDED_STEMS: [&str; 2] = ["inter-regular", "inter-bold"];
    const EMBEDDED_LICENSE: (&str, &str) = ("inter", "assets/fonts/LICENSES/OFL-Inter.txt");
    println!("cargo:rerun-if-env-changed=NEXUSAI_FONT_PACK_DIR");
    println!("cargo:rerun-if-env-changed=NEXUSAI_FONT_PACKS_SHA256");
    let manifest_dir =
        PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| ".".into()));
    let dir = std::env::var("NEXUSAI_FONT_PACK_DIR").unwrap_or_else(|_| ".state/fonts".into());
    let dir = {
        let p = PathBuf::from(&dir);
        if p.is_absolute() {
            p
        } else {
            manifest_dir.join(p)
        }
    };
    let enabled = std::env::var_os("CARGO_FEATURE_FONTS_EMBEDDED").is_some();
    let mut generated = String::from(
        "// @generated by build.rs (generate_embedded_fonts).\n\
         pub static EMBEDDED: &[(&str, &[u8])] = &[\n",
    );
    let mut hasher = sha2::Sha256::new();
    let mut embedded = 0usize;
    for stem in EMBEDDED_STEMS {
        let path = dir.join(format!("{stem}.nxf"));
        println!("cargo:rerun-if-changed={}", path.display());
        if !enabled {
            continue;
        }
        if let Ok(bytes) = std::fs::read(&path) {
            hasher.update(stem.as_bytes());
            hasher.update(&bytes);
            embedded += 1;
            generated.push_str(&format!(
                "    ({stem:?}, include_bytes!({:?})),\n",
                path.display().to_string()
            ));
        }
    }
    generated.push_str("];\n");
    generated.push_str("pub static EMBEDDED_LICENSES: &[(&str, &str)] = &[\n");
    let license = manifest_dir.join(EMBEDDED_LICENSE.1);
    println!("cargo:rerun-if-changed={}", license.display());
    if embedded > 0 {
        assert!(
            license.is_file(),
            "embedding the {} font packs needs its licence text at {}",
            EMBEDDED_LICENSE.0,
            license.display()
        );
        generated.push_str(&format!(
            "    ({:?}, include_str!({:?})),\n",
            EMBEDDED_LICENSE.0,
            license.display().to_string()
        ));
    }
    generated.push_str("];\n");
    std::fs::write(out_dir.join("embedded_fonts.rs"), generated).expect("write embedded_fonts.rs");

    if !enabled {
        return;
    }
    let pin = std::env::var("NEXUSAI_FONT_PACKS_SHA256").ok();
    if embedded == 0 {
        assert!(
            pin.is_none(),
            "NEXUSAI_FONT_PACKS_SHA256 is set but no font packs were found in {} (make font-packs)",
            dir.display()
        );
        println!(
            "cargo:warning=fonts: NO font packs embedded (none in {}; run `make font-packs`) — GUI text is the builtin font only",
            dir.display()
        );
        return;
    }
    let got = hex_lower(&hasher.finalize());
    match pin {
        Some(want) => assert!(
            want.trim().eq_ignore_ascii_case(&got),
            "embedded font packs do not match NEXUSAI_FONT_PACKS_SHA256: want {want}, got {got}"
        ),
        None => println!(
            "cargo:warning=fonts: {embedded} font pack(s) embedded, UNPINNED (sha256={got}); set NEXUSAI_FONT_PACKS_SHA256 to pin"
        ),
    }
}

/// Packs `.agents/nexusai` (tools/skills/prompts/router.json) into the
/// `NXAS1` agentic seed archive `src/kernel/agentic_seed.rs` embeds via
/// `include_bytes!`. Boards wipe their filesystem every boot (see
/// handbook.rs), so the operator-editable defaults in `.agents/nexusai`
/// must travel inside the kernel image; this is the build-time half of that
/// pipeline — `tools/build_agentic_bundle.py` is the single validator +
/// packer (host Python, mirroring the on-device parsers in
/// `src/kernel/agent_manifest.rs` / frontmatter.rs / `plan_template.rs`) so a
/// malformed manifest fails the *build*, not a booted board.
/// Spec: docs/superpowers/specs/2026-10-11-agent-router-skills-design.md §8.
fn generate_agentic_seed(out_dir: &Path) {
    use sha2::Digest as _;

    println!("cargo:rerun-if-changed=.agents/nexusai");
    emit_rerun_if_changed_files(Path::new(".agents/nexusai"));
    println!("cargo:rerun-if-changed=tools/build_agentic_bundle.py");
    println!("cargo:rerun-if-changed=tools/agentic_schema.json");
    println!("cargo:rerun-if-env-changed=AGENTIC_SEED_SHA256");
    let out = out_dir.join("agentic_seed.bin");
    let py = std::env::var("PYTHON").unwrap_or_else(|_| "python3".into());
    let status = std::process::Command::new(py)
        .args([
            "tools/build_agentic_bundle.py",
            "--source",
            ".agents/nexusai",
            "--output",
        ])
        .arg(&out)
        .status()
        .expect("python3 is required to pack .agents/nexusai (tools/build_agentic_bundle.py)");
    assert!(
        status.success(),
        "agentic bundle validation failed — see errors above"
    );
    let bytes = std::fs::read(&out).unwrap();
    let got = hex_lower(&sha2::Sha256::digest(&bytes));
    match std::env::var("AGENTIC_SEED_SHA256") {
        Ok(want) if !want.trim().is_empty() => {
            let want = want.trim();
            assert!(got == want, "agentic seed hash {got} != pinned {want}");
        }
        _ => println!(
            "cargo:warning=agentic seed UNPINNED (sha256={got}); set AGENTIC_SEED_SHA256 to pin"
        ),
    }
}

/// Chunks + embeds the compiled-in handbook corpus (`handbook_data`) with the
/// pure `rag_chunker` splitter/embedder and serializes the precomputed RAG
/// index to `$OUT_DIR/handbook_index.bin`, which `src/kernel/handbook.rs`
/// embeds as `HANDBOOK_INDEX_BLOB` and bulk-loads at boot via
/// `rag::load_precomputed_handbook` (2026-10-26: replaces the per-boot
/// chunk/embed pass; the RAG embedder is deterministic lexical hashing, so
/// the work is repeatable at build time).  Bit-exactness against live
/// indexing is pinned by the `handbook_tests` parity test; blob/image skew is
/// additionally rejected at load by the header's FNV-1a source hash.
fn generate_handbook_index(out_dir: &Path) {
    println!("cargo:rerun-if-changed=docs/ondevice_handbook");
    emit_rerun_if_changed_files(Path::new("docs/ondevice_handbook"));
    println!("cargo:rerun-if-changed=HANDBOOK.md");
    println!("cargo:rerun-if-changed=src/kernel/rag_chunker.rs");
    println!("cargo:rerun-if-changed=src/kernel/handbook_data.rs");

    let mut source_hash = rag_chunker::SOURCE_HASH_BASIS;
    let mut records: Vec<rag_chunker::ChunkRecord<'_>> = Vec::new();
    handbook_data::for_each_source_doc(|path, body| {
        source_hash = rag_chunker::source_hash_fold(source_hash, path.as_bytes(), body.as_bytes());
        let body = body.as_bytes();
        let mut spans = rag_chunker::ChunkSpans::new(body);
        while let Some((start, end)) = spans.next_span() {
            records.push(rag_chunker::record_for_chunk(
                path.as_bytes(),
                &body[start..end],
            ));
        }
    });
    let mut blob = vec![0u8; rag_chunker::blob_size(records.len())];
    let written = rag_chunker::write_blob(&mut blob, source_hash, &records)
        .expect("handbook index blob buffer sized by blob_size");
    blob.truncate(written);
    std::fs::write(out_dir.join("handbook_index.bin"), &blob)
        .unwrap_or_else(|e| panic!("cannot write $OUT_DIR/handbook_index.bin: {e}"));
}

/// Lowercase hex of a digest (build-script helper; no `hex` crate).
fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// SHA-256 hex of the interaction-log sealing key, for the build line (so a
/// release record can name which key its text records are sealed to).
fn sha256_hex_io(data: &[u8]) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
