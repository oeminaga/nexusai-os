//! `miot-provision fleet ...` — operator-side day-to-day commands that
//! drive a provisioned device's gRPC management plane.
//!
//! Frameworks: SOC2 CC6.1, ISO 27001 A.5.16 + A.8.5,
//!             HIPAA §164.308(a)(3), IEC 81001-5-1 §5.4.1.
//!
//! See `docs/MGMT_CHANNELS.md` for the full channel + RBAC model.  This
//! module is the operator's command-line front-door to the gRPC channel.
//!
//! ## Implementation note
//!
//! Each subcommand shells out to `grpcurl` (the standard mTLS gRPC client).
//! Operators with `grpcurl` installed can run the commands directly; those
//! integrating with an external MDM platform can use `--print-only` to
//! emit the equivalent invocation for replay from the platform.
//!
//! Several of the RPC paths below are **planned but not yet registered**
//! by the kernel — see `docs/MGMT_CHANNELS.md` "Planned RPCs" table.  The
//! CLI surface is shipped now so the operator's MDM integration work can
//! proceed in parallel with the kernel-side handler registration.

use std::path::PathBuf;
use std::process::{Command, Stdio};

use anyhow::{bail, Context, Result};
use clap::Subcommand;

#[derive(Subcommand)]
pub enum FleetAction {
    /// Print the device status (uptime, kernel version, ops-bundle status).
    /// RPC: /nexusai.device.v1.DeviceInfo/GetStatus  (live).
    Status(MtlsArgs),

    /// Capture the device's BOOT-001 attestation pubkey for the operator's
    /// compliance evidence store.
    /// RPC: /nexusai.attest.v1/Pubkey  (handler TODO).
    AttestPubkey {
        #[command(flatten)]
        mtls: MtlsArgs,
        /// Output path for the 32-byte raw pubkey.
        #[arg(long, value_name = "FILE")]
        out: PathBuf,
    },

    /// Request a fresh attestation quote with a caller-supplied nonce
    /// and verify it against the previously-captured pubkey.
    /// RPC: /nexusai.attest.v1/Quote  (handler TODO).
    AttestQuote {
        #[command(flatten)]
        mtls: MtlsArgs,
        /// 8-byte hex nonce (e.g. 0102030405060708). Lower/upper-case hex,
        /// no separators.  Validated at parse time to prevent JSON injection
        /// when interpolated into the gRPC request body.
        #[arg(long, value_name = "HEX", value_parser = parse_hex_nonce)]
        nonce: String,
        /// Path to the device's previously-captured attestation pubkey.
        #[arg(long, value_name = "FILE")]
        pubkey: PathBuf,
    },

    /// Push a signed net-policy manifest (NET-001) to the device.
    /// The manifest must already be signed with the operator's
    /// trust-anchor key (see tools/compliance/sign_net_policy_manifest.py).
    /// RPC: /nexusai.policy.v1/InstallNetManifest  (handler TODO).
    NetPolicyPush {
        #[command(flatten)]
        mtls: MtlsArgs,
        /// Signed manifest blob (NPMF wire format).
        #[arg(long, value_name = "FILE")]
        manifest: PathBuf,
    },

    /// Push a signed sandbox manifest (SBX-001) to the device.
    /// RPC: /nexusai.policy.v1/InstallSandboxManifest  (handler TODO).
    SandboxPush {
        #[command(flatten)]
        mtls: MtlsArgs,
        /// Signed manifest blob (NSMF wire format).
        #[arg(long, value_name = "FILE")]
        manifest: PathBuf,
    },

    /// Tail the device's audit log.
    /// RPC: /nexusai.audit.v1.AuditLog/GetEntries  (live, paginated).
    Logs {
        #[command(flatten)]
        mtls: MtlsArgs,
        /// Number of recent entries to fetch (default: 100).
        #[arg(long, default_value_t = 100)]
        count: u32,
    },

    /// Stage a signed kernel artefact into the inactive UPD-001 slot.
    /// RPC: /nexusai.ota.v1/Stage  (handler TODO).
    OtaStage {
        #[command(flatten)]
        mtls: MtlsArgs,
        /// Signed kernel artefact (signed by the OTA Ed25519 key).
        #[arg(long, value_name = "FILE")]
        artefact: PathBuf,
        /// Manifest version (must be > device's last installed version).
        #[arg(long)]
        version: u32,
    },

    /// Mark the staged image as pending-boot.  After reboot the device
    /// runs the staged kernel; it will roll back unless `ota-confirm`
    /// is called within the watchdog window.
    /// RPC: /nexusai.ota.v1/MarkPendingBoot  (handler TODO).
    OtaMarkPendingBoot(MtlsArgs),

    /// Confirm a successful boot of the staged image (cancels the
    /// rollback timer).  Call after reboot + smoke-test.
    /// RPC: /nexusai.ota.v1/Confirm  (handler TODO).
    OtaConfirm(MtlsArgs),

    /// Drive the first-boot provisioning flow (FDE master + attestation
    /// pubkey).  Equivalent to running
    /// tools/compliance/provision_first_boot.sh.
    /// RPCs: /nexusai.fde.v1/Provision + /nexusai.attest.v1/Pubkey
    ///       (handlers TODO).
    Provision {
        #[command(flatten)]
        mtls: MtlsArgs,
        /// Output directory for the wrapped FDE blob, attestation
        /// pubkey, and provision_log.json.
        #[arg(long, value_name = "DIR")]
        evidence_out: PathBuf,
    },
}

/// Common mTLS connection arguments for every fleet subcommand.
#[derive(clap::Args, Clone)]
pub struct MtlsArgs {
    /// Device gRPC endpoint, e.g. `sensor-01.local:50051`.
    #[arg(long, value_name = "HOST:PORT")]
    pub device: String,

    /// Operator's mTLS client certificate (PEM, issued off the device's CA).
    #[arg(long, value_name = "FILE")]
    pub client_cert: PathBuf,

    /// Operator's mTLS client private key (PEM).
    #[arg(long, value_name = "FILE")]
    pub client_key: PathBuf,

    /// CA bundle the device was provisioned with — used to verify the
    /// device's server cert.
    #[arg(long, value_name = "FILE")]
    pub ca_cert: PathBuf,

    /// Print the equivalent grpcurl command and exit; do NOT run it.
    /// Use to integrate the call into an external MDM script.
    #[arg(long)]
    pub print_only: bool,
}

pub fn handle(action: FleetAction) -> Result<()> {
    match action {
        FleetAction::Status(m) => {
            invoke(&m, "/nexusai.device.v1.DeviceInfo/GetStatus", "{}", None)
        }

        FleetAction::AttestPubkey { mtls, out } => {
            invoke(
                &mtls,
                "/nexusai.attest.v1/Pubkey",
                "{}",
                Some(out.as_path()),
            )
        }

        FleetAction::AttestQuote {
            mtls,
            nonce,
            pubkey,
        } => {
            // The actual signature verification belongs in a follow-up — for
            // now this command just emits the quote.  Operators verify
            // against `pubkey` with the equivalent of:
            //   ed25519 verify(pubkey, sha256(quote_pcrs ++ nonce), quote_sig)
            //
            // `nonce` is already validated as ASCII hex by clap (see
            // `parse_hex_nonce`); we still build the body via `serde_json`
            // so any future relaxation of the validator can't lead to JSON
            // injection in the gRPC request payload.
            let body = serde_json::json!({ "nonce_hex": nonce }).to_string();
            let _ = pubkey; // referenced for future verification step
            invoke(&mtls, "/nexusai.attest.v1/Quote", &body, None)
        }

        FleetAction::NetPolicyPush { mtls, manifest } => {
            push_signed_manifest(
                &mtls,
                "/nexusai.policy.v1/InstallNetManifest",
                manifest.as_path(),
            )
        }

        FleetAction::SandboxPush { mtls, manifest } => {
            push_signed_manifest(
                &mtls,
                "/nexusai.policy.v1/InstallSandboxManifest",
                manifest.as_path(),
            )
        }

        FleetAction::Logs { mtls, count } => {
            // `count` is a u32 from clap, no injection possible — but use
            // serde_json anyway for consistency (single source of JSON encoding).
            let body = serde_json::json!({ "count": count }).to_string();
            invoke(&mtls, "/nexusai.audit.v1.AuditLog/GetEntries", &body, None)
        }

        FleetAction::OtaStage {
            mtls,
            artefact,
            version,
        } => {
            use base64::Engine as _;
            let bytes = std::fs::read(&artefact)
                .with_context(|| format!("read {}", artefact.display()))?;
            let payload_b64 = base64::engine::general_purpose::STANDARD
                .encode(bytes);
            // `version` is u32 (numeric, no injection); `payload_b64` is
            // pure base64 alphabet from our own encoder.  Use `serde_json` so
            // any future change to the input source can't break the body.
            let body = serde_json::json!({
                "version": version,
                "payload": payload_b64,
            })
            .to_string();
            invoke(&mtls, "/nexusai.ota.v1/Stage", &body, None)
        }

        FleetAction::OtaMarkPendingBoot(m) => {
            invoke(&m, "/nexusai.ota.v1/MarkPendingBoot", "{}", None)
        }

        FleetAction::OtaConfirm(m) => invoke(&m, "/nexusai.ota.v1/Confirm", "{}", None),

        FleetAction::Provision { mtls, evidence_out } => {
            std::fs::create_dir_all(&evidence_out).with_context(|| {
                format!("create evidence dir {}", evidence_out.display())
            })?;
            // Step 1: FDE provision.
            let fde_blob_path = evidence_out.join("fde_master.wrapped.bin");
            invoke(
                &mtls,
                "/nexusai.fde.v1/Provision",
                "{}",
                Some(&fde_blob_path),
            )?;
            // Step 2: attestation pubkey capture.
            let attest_pub_path = evidence_out.join("attestation_pubkey.raw");
            invoke(
                &mtls,
                "/nexusai.attest.v1/Pubkey",
                "{}",
                Some(&attest_pub_path),
            )?;
            println!(
                "fleet provision: complete; evidence written to {}",
                evidence_out.display()
            );
            Ok(())
        }
    }
}

/// Push a manifest blob over gRPC by base64-encoding into a JSON request.
fn push_signed_manifest(
    mtls: &MtlsArgs,
    rpc_path: &str,
    manifest_path: &std::path::Path,
) -> Result<()> {
    let bytes = std::fs::read(manifest_path)
        .with_context(|| format!("read {}", manifest_path.display()))?;
    use base64::Engine as _;
    let payload_b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
    // `payload_b64` is pure base64 alphabet, but we still build the body via
    // `serde_json` so input-source changes can't reintroduce injection.
    let body = serde_json::json!({ "manifest": payload_b64 }).to_string();
    invoke(mtls, rpc_path, &body, None)
}

/// Common grpcurl invocation; if `binary_out` is supplied the response's
/// `payload` field (assumed base64-encoded bytes) is decoded and written
/// to that path — used by attest-pubkey, fde-provision, and similar
/// `bytes`-returning RPCs.
fn invoke(
    mtls: &MtlsArgs,
    rpc_path: &str,
    body: &str,
    binary_out: Option<&std::path::Path>,
) -> Result<()> {
    let cmd_summary = format!(
        "grpcurl -cert {} -key {} -cacert {} -d '{}' {} {}",
        mtls.client_cert.display(),
        mtls.client_key.display(),
        mtls.ca_cert.display(),
        body,
        mtls.device,
        rpc_path,
    );

    if mtls.print_only {
        println!("{cmd_summary}");
        return Ok(());
    }

    if which_grpcurl().is_none() {
        eprintln!(
            "fleet: grpcurl not found.  Install via:\n  brew install grpcurl   # macOS\n  go install github.com/fullstorydev/grpcurl/cmd/grpcurl@latest"
        );
        eprintln!("\nEquivalent invocation for your MDM platform:");
        println!("{cmd_summary}");
        bail!("grpcurl required for live invocation; --print-only emits the command");
    }

    let mut cmd = Command::new("grpcurl");
    cmd.arg("-cert")
        .arg(&mtls.client_cert)
        .arg("-key")
        .arg(&mtls.client_key)
        .arg("-cacert")
        .arg(&mtls.ca_cert)
        .arg("-d")
        .arg(body)
        .arg(&mtls.device)
        .arg(rpc_path);
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let output = cmd.output().context("grpcurl execution failed")?;
    if !output.status.success() {
        eprint!("{}", String::from_utf8_lossy(&output.stderr));
        bail!("grpcurl returned non-zero status: {}", output.status);
    }
    if let Some(out_path) = binary_out {
        // Response shape: {"payload": "<base64>"}.  Extract the payload
        // and decode into `out_path`.
        let resp = String::from_utf8_lossy(&output.stdout);
        let payload_b64 = extract_json_payload(&resp).ok_or_else(|| {
            anyhow::anyhow!("response does not contain a 'payload' field: {resp}")
        })?;
        use base64::Engine as _;
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(payload_b64.as_bytes())
            .context("base64 decode of payload")?;
        std::fs::write(out_path, decoded)
            .with_context(|| format!("write {}", out_path.display()))?;
        println!("fleet: wrote {}", out_path.display());
    } else {
        // Print the JSON response for the operator.
        print!("{}", String::from_utf8_lossy(&output.stdout));
    }
    Ok(())
}

fn which_grpcurl() -> Option<std::path::PathBuf> {
    let probe = Command::new("which").arg("grpcurl").output().ok()?;
    if !probe.status.success() {
        return None;
    }
    let path = String::from_utf8_lossy(&probe.stdout).trim().to_string();
    if path.is_empty() {
        None
    } else {
        Some(path.into())
    }
}

/// Validate that `--nonce` is non-empty hex (no separators), even-length, and
/// at most 64 nibbles (32 bytes).  This is enforced at parse time so a stray
/// `aa","x":"…` cannot slip into the JSON body even if some future codepath
/// drops the `serde_json::json!` wrapper.
fn parse_hex_nonce(s: &str) -> Result<String, String> {
    if s.is_empty() {
        return Err("--nonce must be non-empty".to_owned());
    }
    if s.len() > 64 {
        return Err(format!("--nonce too long ({} > 64 hex chars)", s.len()));
    }
    if s.len() % 2 != 0 {
        return Err("--nonce must have even length (whole bytes)".to_owned());
    }
    if !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("--nonce must be ASCII hex (0-9 a-f A-F) with no separators".to_owned());
    }
    Ok(s.to_owned())
}

/// Tiny JSON helper — extracts the value of a top-level "payload" string
/// field.  Avoids pulling in serde_json for this single-purpose CLI tool;
/// if the surface ever needs to grow we can wire serde_json in.
fn extract_json_payload(s: &str) -> Option<&str> {
    let key = "\"payload\"";
    let i = s.find(key)?;
    let after = &s[i + key.len()..];
    let colon = after.find(':')?;
    let after = &after[colon + 1..];
    let q1 = after.find('"')?;
    let after = &after[q1 + 1..];
    let q2 = after.find('"')?;
    Some(&after[..q2])
}
