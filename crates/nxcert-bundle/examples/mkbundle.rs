//! Development-only NXCB0001 key, signer and bundle generator.
//!
//! Private keys are raw 32-byte seeds and are never printed.  This example is
//! intentionally outside the dependency-free, no_std library.

use ed25519_dalek::{Signer as _, SigningKey as EdSigningKey};
use ml_dsa::{Keypair as _, MlDsa65, SigningKey as MlSigningKey, B32};
use nxcert_bundle::{
    assemble, bundle_message, encode_body, encode_signer, signer_message, BodyFields, ClientIn,
    Kind, RecipientIn, SignerFields, Version, MAX_FILE, SIGNER_LEN,
};
use rand::{rngs::SysRng, TryRng};
use serde::Deserialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::{env, fs, process};

const USAGE: &str = "usage:\n  mkbundle keygen <out-prefix>\n  mkbundle signer --root <prefix> --key <prefix> --key-id N --not-before S --not-after S [--revokes-below N] -o signer.bin\n  mkbundle bundle --signer signer.bin --key <prefix> --spec bundle.json -o out.nxcb\n           [--client <64hex fp>:<scope mask>:<client id>]... [--revoke-fp <64hex fp>]... [--v1]\n\nbundle writes NXCB0002 (v2) by default; --v1 writes a legacy NXCB0001 body,\nwhich cannot carry --client / --revoke-fp.  The mask is decimal or 0x-hex.";

type Result<T> = std::result::Result<T, String>;

struct KeyPair {
    ed: EdSigningKey,
    ml: MlSigningKey<MlDsa65>,
    ml_seed: [u8; 32],
}

impl KeyPair {
    fn generate() -> Self {
        let mut ed_seed = [0u8; 32];
        let mut ml_seed = [0u8; 32];
        SysRng
            .try_fill_bytes(&mut ed_seed)
            .expect("OS entropy for Ed25519 key");
        SysRng
            .try_fill_bytes(&mut ml_seed)
            .expect("OS entropy for ML-DSA key");
        Self::from_seeds(ed_seed, ml_seed)
    }

    fn load(prefix: &Path) -> Result<Self> {
        let ed_seed = read_array::<32>(&key_path(prefix, ".ed25519"))?;
        let ml_seed = read_array::<32>(&key_path(prefix, ".mldsa65"))?;
        Ok(Self::from_seeds(ed_seed, ml_seed))
    }

    fn from_seeds(ed_seed: [u8; 32], ml_seed: [u8; 32]) -> Self {
        let ed = EdSigningKey::from_bytes(&ed_seed);
        let ml = MlSigningKey::<MlDsa65>::from_seed(&B32::from(ml_seed));
        Self { ed, ml, ml_seed }
    }

    fn ed_public(&self) -> [u8; 32] {
        self.ed.verifying_key().to_bytes()
    }

    fn ml_public(&self) -> [u8; 1952] {
        let encoded = self.ml.verifying_key().encode();
        let mut public = [0u8; 1952];
        public.copy_from_slice(encoded.as_slice());
        public
    }

    fn write_private(&self, prefix: &Path) -> Result<()> {
        write_secret(&key_path(prefix, ".ed25519"), &self.ed.to_bytes())?;
        write_secret(&key_path(prefix, ".mldsa65"), &self.ml_seed)
    }

    fn sign(&self, message: &[u8]) -> Result<([u8; 64], [u8; 3309])> {
        let ed = self.ed.sign(message).to_bytes();
        let encoded_ml = self
            .ml
            .expanded_key()
            .sign_deterministic(message, &[])
            .map_err(|_| "ML-DSA-65 signing failed".to_owned())?
            .encode();
        let mut ml = [0u8; 3309];
        ml.copy_from_slice(encoded_ml.as_slice());
        Ok((ed, ml))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BundleSpec {
    tenant: String,
    group: String,
    seq: u64,
    issued_at: u64,
    not_after: u64,
    ca: Vec<String>,
    recipients: Vec<RecipientSpec>,
    revoked: Vec<String>,
    identities: Vec<IdentitySpec>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RecipientSpec {
    kind: RecipientKind,
    name: String,
    cert: String,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum RecipientKind {
    Workstation,
    Recovery,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IdentitySpec {
    serial: String,
    cert: String,
}

fn main() {
    if let Err(error) = run() {
        eprintln!("mkbundle: {error}");
        process::exit(2);
    }
}

fn run() -> Result<()> {
    let mut args = env::args().skip(1);
    match args.next().as_deref() {
        Some("keygen") => {
            let prefix = args.next().ok_or_else(|| USAGE.to_owned())?;
            if args.next().is_some() {
                return Err(format!("keygen takes one output prefix\n{USAGE}"));
            }
            keygen(Path::new(&prefix))
        }
        Some("signer") => {
            let args = parse_options(
                args,
                &[
                    "--root",
                    "--key",
                    "--key-id",
                    "--not-before",
                    "--not-after",
                    "--revokes-below",
                    "-o",
                ],
            )?;
            make_signer(&args)
        }
        Some("bundle") => {
            let (args, policy) = parse_bundle_options(args)?;
            make_bundle(&args, &policy)
        }
        Some("--help" | "-h") => {
            println!("{USAGE}");
            Ok(())
        }
        _ => Err(USAGE.to_owned()),
    }
}

fn keygen(prefix: &Path) -> Result<()> {
    let keys = KeyPair::generate();
    keys.write_private(prefix)?;
    write_file(&key_path(prefix, ".ed25519.pub"), &keys.ed_public())?;
    write_file(&key_path(prefix, ".mldsa65.pub"), &keys.ml_public())
}

fn make_signer(args: &HashMap<String, String>) -> Result<()> {
    let root = KeyPair::load(Path::new(required(args, "--root")?))?;
    let signer_prefix = Path::new(required(args, "--key")?);
    let key_id = parse_u32(required(args, "--key-id")?, "--key-id")?;
    let not_before = parse_u64(required(args, "--not-before")?, "--not-before")?;
    let not_after = parse_u64(required(args, "--not-after")?, "--not-after")?;
    let revokes_below = match args.get("--revokes-below") {
        Some(value) => parse_u32(value, "--revokes-below")?,
        None => 0,
    };
    if not_before >= not_after {
        return Err("signer not-before must be earlier than not-after".to_owned());
    }

    let fields = SignerFields {
        key_id,
        not_before,
        not_after,
        revokes_below,
        ed25519_pk: read_array::<32>(&key_path(signer_prefix, ".ed25519.pub"))?,
        mldsa65_pk: read_array::<1952>(&key_path(signer_prefix, ".mldsa65.pub"))?,
    };
    let message = signer_message(&fields);
    let (root_ed, root_ml) = root.sign(&message)?;
    let signer = encode_signer(&fields, &root_ed, &root_ml);
    write_file(Path::new(required(args, "-o")?), &signer)
}

/// Repeatable v2 policy flags of `mkbundle bundle` (2026-12-01, zero-trust
/// client policy from the trust bundle; dev/test fixtures only).
#[derive(Default)]
struct PolicyArgs {
    clients: Vec<ClientIn>,
    revoked_fp: Vec<[u8; 32]>,
    v1: bool,
}

fn parse_bundle_options(
    args: impl IntoIterator<Item = String>,
) -> Result<(HashMap<String, String>, PolicyArgs)> {
    let mut rest = Vec::new();
    let mut policy = PolicyArgs::default();
    let mut args = args.into_iter();
    while let Some(flag) = args.next() {
        match flag.as_str() {
            "--v1" => policy.v1 = true,
            "--client" => {
                let value = args.next().ok_or("missing value for --client")?;
                policy.clients.push(parse_client(&value)?);
            }
            "--revoke-fp" => {
                let value = args.next().ok_or("missing value for --revoke-fp")?;
                policy.revoked_fp.push(decode_fp(&value)?);
            }
            _ => {
                rest.push(flag);
                if let Some(value) = args.next() {
                    rest.push(value);
                }
            }
        }
    }
    if policy.v1 && (!policy.clients.is_empty() || !policy.revoked_fp.is_empty()) {
        return Err("--v1 bundles cannot carry --client or --revoke-fp".to_owned());
    }
    let options = parse_options(rest, &["--signer", "--key", "--spec", "-o"])?;
    Ok((options, policy))
}

fn parse_client(value: &str) -> Result<ClientIn> {
    let mut parts = value.split(':');
    let (Some(fp), Some(mask), Some(id), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(format!("--client wants <fp>:<mask>:<id>, got {value:?}"));
    };
    let scope_mask = match mask.strip_prefix("0x") {
        Some(hex) => u64::from_str_radix(hex, 16),
        None => mask.parse(),
    }
    .map_err(|error| format!("invalid --client mask {mask:?}: {error}"))?;
    Ok(ClientIn {
        fp: decode_fp(fp)?,
        scope_mask,
        client_id: parse_u32(id, "--client id")?,
    })
}

fn decode_fp(value: &str) -> Result<[u8; 32]> {
    let bytes = decode_hex(value, "fingerprint")?;
    let actual = bytes.len();
    bytes
        .try_into()
        .map_err(|_| format!("fingerprint must be 64 hex characters, got {actual} bytes"))
}

fn make_bundle(args: &HashMap<String, String>, policy: &PolicyArgs) -> Result<()> {
    let version = if policy.v1 { Version::V1 } else { Version::V2 };
    let signer = read_file(Path::new(required(args, "--signer")?))?;
    if signer.len() != SIGNER_LEN {
        return Err(format!(
            "signer certificate must be {SIGNER_LEN} bytes, got {}",
            signer.len()
        ));
    }
    let key_id_bytes: [u8; 4] = signer
        .get(..4)
        .ok_or_else(|| "signer certificate is truncated".to_owned())?
        .try_into()
        .map_err(|_| "signer certificate is truncated".to_owned())?;
    let key_id = u32::from_le_bytes(key_id_bytes);
    let signer_keys = KeyPair::load(Path::new(required(args, "--key")?))?;
    let spec_path = Path::new(required(args, "--spec")?);
    let spec_text = fs::read_to_string(spec_path)
        .map_err(|error| format!("cannot read {}: {error}", spec_path.display()))?;
    let spec: BundleSpec = serde_json::from_str(&spec_text)
        .map_err(|error| format!("invalid {}: {error}", spec_path.display()))?;
    let base = spec_path.parent().unwrap_or_else(|| Path::new("."));

    let ca = read_paths(base, &spec.ca)?;
    let ca_refs: Vec<&[u8]> = ca.iter().map(Vec::as_slice).collect();
    let recipient_certs = read_paths(
        base,
        &spec
            .recipients
            .iter()
            .map(|recipient| recipient.cert.clone())
            .collect::<Vec<_>>(),
    )?;
    let recipients: Vec<RecipientIn<'_>> = spec
        .recipients
        .iter()
        .zip(&recipient_certs)
        .map(|(recipient, der)| RecipientIn {
            kind: match recipient.kind {
                RecipientKind::Workstation => Kind::Workstation,
                RecipientKind::Recovery => Kind::Recovery,
            },
            name: &recipient.name,
            der,
        })
        .collect();
    let revoked: Vec<Vec<u8>> = spec
        .revoked
        .iter()
        .map(|serial| decode_hex(serial, "revoked serial"))
        .collect::<Result<_>>()?;
    let revoked_refs: Vec<&[u8]> = revoked.iter().map(Vec::as_slice).collect();
    let identity_certs = read_paths(
        base,
        &spec
            .identities
            .iter()
            .map(|identity| identity.cert.clone())
            .collect::<Vec<_>>(),
    )?;
    let identities: Vec<(&str, &[u8])> = spec
        .identities
        .iter()
        .zip(&identity_certs)
        .map(|(identity, der)| (identity.serial.as_str(), der.as_slice()))
        .collect();

    let body = encode_body(&BodyFields {
        version,
        tenant: decode_id(&spec.tenant, "tenant")?,
        group: decode_id(&spec.group, "group")?,
        seq: spec.seq,
        issued_at: spec.issued_at,
        not_after: spec.not_after,
        ca: &ca_refs,
        recipients: &recipients,
        revoked: &revoked_refs,
        identities: &identities,
        clients: &policy.clients,
        revoked_fp: &policy.revoked_fp,
    })
    .map_err(|refusal| format!("bundle body refused ({}): {refusal:?}", refusal.label()))?;
    let message = bundle_message(version, key_id, &body);
    let (ed, ml) = signer_keys.sign(&message)?;
    let bundle = assemble(version, &signer, &body, &ed, &ml);
    if bundle.len() > MAX_FILE {
        return Err(format!(
            "bundle is {} bytes, exceeding the {MAX_FILE}-byte limit",
            bundle.len()
        ));
    }
    write_file(Path::new(required(args, "-o")?), &bundle)
}

fn parse_options(
    args: impl IntoIterator<Item = String>,
    allowed: &[&str],
) -> Result<HashMap<String, String>> {
    let mut args = args.into_iter();
    let mut options = HashMap::new();
    while let Some(flag) = args.next() {
        if !allowed.contains(&flag.as_str()) {
            return Err(format!("unknown argument {flag}\n{USAGE}"));
        }
        let value = args
            .next()
            .ok_or_else(|| format!("missing value for {flag}"))?;
        if options.insert(flag.clone(), value).is_some() {
            return Err(format!("duplicate argument {flag}"));
        }
    }
    Ok(options)
}

fn required<'a>(args: &'a HashMap<String, String>, name: &str) -> Result<&'a str> {
    args.get(name)
        .map(String::as_str)
        .ok_or_else(|| format!("missing required argument {name}"))
}

fn parse_u32(value: &str, name: &str) -> Result<u32> {
    value
        .parse()
        .map_err(|error| format!("invalid {name} value {value:?}: {error}"))
}

fn parse_u64(value: &str, name: &str) -> Result<u64> {
    value
        .parse()
        .map_err(|error| format!("invalid {name} value {value:?}: {error}"))
}

fn key_path(prefix: &Path, suffix: &str) -> PathBuf {
    let mut path = prefix.as_os_str().to_os_string();
    path.push(suffix);
    PathBuf::from(path)
}

fn read_file(path: &Path) -> Result<Vec<u8>> {
    fs::read(path).map_err(|error| format!("cannot read {}: {error}", path.display()))
}

fn read_array<const N: usize>(path: &Path) -> Result<[u8; N]> {
    let bytes = read_file(path)?;
    let actual = bytes.len();
    bytes.try_into().map_err(|_| {
        format!(
            "{} must contain exactly {N} bytes, got {actual}",
            path.display()
        )
    })
}

fn write_file(path: &Path, bytes: &[u8]) -> Result<()> {
    fs::write(path, bytes).map_err(|error| format!("cannot write {}: {error}", path.display()))
}

/// Private seed file: owner-only (0600) and created fresh — any existing
/// entry, a planted symlink included, is unlinked first and the new file is
/// opened `create_new` (O_EXCL, never follows a link).  2026-11-26 cert e2e
/// harness review I1: the seeds were written with the umask default (0644).
fn write_secret(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write as _;
    match fs::remove_file(path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("cannot replace {}: {error}", path.display())),
    }
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    options
        .open(path)
        .and_then(|mut file| file.write_all(bytes))
        .map_err(|error| format!("cannot write {}: {error}", path.display()))
}

fn read_paths(base: &Path, paths: &[String]) -> Result<Vec<Vec<u8>>> {
    paths
        .iter()
        .map(|path| read_file(&base.join(path)))
        .collect()
}

fn decode_hex(value: &str, field: &str) -> Result<Vec<u8>> {
    hex::decode(value).map_err(|error| format!("invalid {field} hex {value:?}: {error}"))
}

fn decode_id(value: &str, field: &str) -> Result<[u8; 16]> {
    let bytes = decode_hex(value, field)?;
    let actual = bytes.len();
    bytes.try_into().map_err(|_| {
        format!("{field} must be 32 hexadecimal characters (16 bytes), got {actual} bytes")
    })
}
