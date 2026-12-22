use std::{
    error::Error,
    fmt, fs,
    io::Read,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

use base64::{engine::general_purpose::STANDARD, Engine as _};
use ed25519_dalek::{Signer as _, SigningKey as EdSigningKey, VerifyingKey as EdVerifyingKey};
use ml_dsa::{
    EncodedSignature, EncodedVerifyingKey, Keypair as _, MlDsa65, Signature as MlSignature,
    SigningKey as MlSigningKey, VerifyingKey as MlVerifyingKey, B32,
};
use nxcert_bundle::SigVerify;
use rand::{rngs::OsRng, RngCore};
use reqwest::{blocking::Client, Method};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use zeroize::Zeroizing;

use crate::{
    config::Environment,
    openbao::OpenBaoError,
    openbao_auth::{self, BlockingTokenSource, Credential},
};

const MAX_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
const MAX_CIPHERTEXT_BYTES: usize = 4096;
/// How long provisioning waits for a new KV v2 store (`stored_ciphertext_when_ready`).
const KV_READY_LIMIT: Duration = Duration::from_secs(10);
const KV_READY_PAUSE: Duration = Duration::from_millis(50);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignerError {
    DevelopmentOnly,
    Configuration,
    Io,
    Crypto,
    Transport,
    Timeout,
    HttpStatus(u16),
    InvalidResponse,
    /// Verify-only start (ruling 1): a signer object is missing or not
    /// readable.  `name` is the OpenBao path (a configured, validated
    /// identifier, never a secret value).
    NotProvisioned {
        object: &'static str,
        name: String,
        status: u16,
    },
}

impl fmt::Display for SignerError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DevelopmentOnly => formatter.write_str("file bundle signer is dev/test only"),
            Self::Configuration => formatter.write_str("invalid bundle signer configuration"),
            Self::Io => formatter.write_str("bundle signer key input could not be read"),
            Self::Crypto => formatter.write_str("hybrid bundle signing failed"),
            Self::Transport => formatter.write_str("OpenBao transit request failed"),
            Self::Timeout => formatter.write_str("OpenBao transit request timed out"),
            Self::HttpStatus(status) => write!(formatter, "OpenBao transit returned HTTP {status}"),
            Self::InvalidResponse => {
                formatter.write_str("OpenBao transit response failed validation")
            }
            Self::NotProvisioned {
                object,
                name,
                status,
            } => write!(
                formatter,
                "bundle signer {object} `{name}` is missing or not readable (OpenBao HTTP \
                 {status}); run `certsvc openbao-provision` with the provisioning token \
                 (README \"OpenBao hardening\")"
            ),
        }
    }
}

impl Error for SignerError {}

impl From<OpenBaoError> for SignerError {
    fn from(error: OpenBaoError) -> Self {
        match error {
            OpenBaoError::Transport => Self::Transport,
            OpenBaoError::Timeout => Self::Timeout,
            OpenBaoError::HttpStatus(status) => Self::HttpStatus(status),
            OpenBaoError::Configuration => Self::Configuration,
            _ => Self::InvalidResponse,
        }
    }
}

/// How [`OpenBaoBundleSigner::initialize`] treats the signer's OpenBao
/// objects (ruling 1 of the production gates design).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InitMode {
    /// Create what is missing: the transit and KV v2 mounts, the Ed25519
    /// and wrapping keys, the wrapped ML-DSA seed.  `certsvc
    /// openbao-provision` (privileged token) and the dev/test serve path.
    Provision,
    /// Create nothing and touch no `sys/` path: read the Ed25519 public key,
    /// the wrapped seed and unwrap it once; anything missing is a start-up
    /// refusal naming it.  The serving process under the production checks.
    VerifyOnly,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SignerPublicKeys {
    pub ed25519: [u8; 32],
    pub mldsa65: [u8; 1952],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SignerOut {
    pub ed25519: [u8; 64],
    pub mldsa65: [u8; 3309],
}

pub trait BundleSigner: Send + Sync + 'static {
    fn sign(&self, msg: &[u8]) -> Result<SignerOut, SignerError>;
    fn public_keys(&self) -> Result<SignerPublicKeys, SignerError>;
}

pub struct HybridVerifier;

impl SigVerify for HybridVerifier {
    fn ed25519(&self, pk: &[u8; 32], msg: &[u8], sig: &[u8; 64]) -> bool {
        let Ok(pk) = EdVerifyingKey::from_bytes(pk) else {
            return false;
        };
        pk.verify_strict(msg, &ed25519_dalek::Signature::from_bytes(sig))
            .is_ok()
    }

    fn mldsa65(&self, pk: &[u8; 1952], msg: &[u8], sig: &[u8; 3309]) -> bool {
        let Ok(encoded_pk) = <&EncodedVerifyingKey<MlDsa65>>::try_from(&pk[..]) else {
            return false;
        };
        let Ok(encoded_sig) = <&EncodedSignature<MlDsa65>>::try_from(&sig[..]) else {
            return false;
        };
        let verifying_key = MlVerifyingKey::<MlDsa65>::decode(encoded_pk);
        let Some(signature) = MlSignature::<MlDsa65>::decode(encoded_sig) else {
            return false;
        };
        verifying_key.verify_with_context(msg, &[], &signature)
    }
}

pub struct FileBundleSigner {
    ed25519_seed: Zeroizing<[u8; 32]>,
    mldsa65_seed: Zeroizing<[u8; 32]>,
}

impl FileBundleSigner {
    pub fn from_seed_bytes(
        environment: Environment,
        ed25519: [u8; 32],
        mldsa65: [u8; 32],
    ) -> Result<Self, SignerError> {
        Self::from_zeroizing_seeds(
            environment,
            Zeroizing::new(ed25519),
            Zeroizing::new(mldsa65),
        )
    }

    fn from_zeroizing_seeds(
        environment: Environment,
        ed25519_seed: Zeroizing<[u8; 32]>,
        mldsa65_seed: Zeroizing<[u8; 32]>,
    ) -> Result<Self, SignerError> {
        if environment == Environment::Prod {
            return Err(SignerError::DevelopmentOnly);
        }
        Ok(Self {
            ed25519_seed,
            mldsa65_seed,
        })
    }

    pub fn from_files(
        environment: Environment,
        ed25519_path: impl AsRef<Path>,
        mldsa65_path: impl AsRef<Path>,
    ) -> Result<Self, SignerError> {
        if environment == Environment::Prod {
            return Err(SignerError::DevelopmentOnly);
        }
        let ed25519 = read_seed(ed25519_path.as_ref())?;
        let mldsa65 = read_seed(mldsa65_path.as_ref())?;
        Self::from_zeroizing_seeds(environment, ed25519, mldsa65)
    }

    fn keys(&self) -> (EdSigningKey, MlSigningKey<MlDsa65>) {
        (
            EdSigningKey::from_bytes(&self.ed25519_seed),
            ml_signing_key(&self.mldsa65_seed),
        )
    }
}

impl BundleSigner for FileBundleSigner {
    fn sign(&self, msg: &[u8]) -> Result<SignerOut, SignerError> {
        let (ed25519, mldsa65) = self.keys();
        let ed25519 = ed25519.sign(msg).to_bytes();
        let encoded = mldsa65
            .expanded_key()
            .sign_deterministic(msg, &[])
            .map_err(|_| SignerError::Crypto)?
            .encode();
        let mut mldsa65_signature = [0_u8; 3309];
        mldsa65_signature.copy_from_slice(encoded.as_slice());
        Ok(SignerOut {
            ed25519,
            mldsa65: mldsa65_signature,
        })
    }

    fn public_keys(&self) -> Result<SignerPublicKeys, SignerError> {
        let (ed25519, mldsa65) = self.keys();
        Ok(public_keys(&ed25519, &mldsa65))
    }
}

fn read_seed(path: &Path) -> Result<Zeroizing<[u8; 32]>, SignerError> {
    let bytes = Zeroizing::new(fs::read(path).map_err(|_| SignerError::Io)?);
    if bytes.len() != 32 {
        return Err(SignerError::Configuration);
    }
    let mut seed = Zeroizing::new([0_u8; 32]);
    seed.copy_from_slice(&bytes);
    Ok(seed)
}

fn ml_signing_key(seed: &[u8; 32]) -> MlSigningKey<MlDsa65> {
    let seed = Zeroizing::new(B32::from(*seed));
    MlSigningKey::<MlDsa65>::from_seed(&seed)
}

fn public_keys(ed25519: &EdSigningKey, mldsa65: &MlSigningKey<MlDsa65>) -> SignerPublicKeys {
    let encoded_ml = mldsa65.verifying_key().encode();
    let mut ml_public = [0_u8; 1952];
    ml_public.copy_from_slice(encoded_ml.as_slice());
    SignerPublicKeys {
        ed25519: ed25519.verifying_key().to_bytes(),
        mldsa65: ml_public,
    }
}

pub struct OpenBaoSignerConfig {
    pub address: String,
    pub credential: Credential,
    /// `CERTSVC_OPENBAO_CA_FILE`: pinned OpenBao server CA (PEM).
    pub ca_file: Option<PathBuf>,
    pub environment: Environment,
    pub transit_mount: String,
    pub ed25519_key: String,
    pub wrapping_key: String,
    pub kv_mount: String,
    pub kv_path: String,
}

impl fmt::Debug for OpenBaoSignerConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("OpenBaoSignerConfig")
            .field("address", &self.address)
            .field("credential", &self.credential)
            .field("ca_file", &self.ca_file)
            .field("environment", &self.environment)
            .field("transit_mount", &self.transit_mount)
            .field("ed25519_key", &self.ed25519_key)
            .field("wrapping_key", &self.wrapping_key)
            .field("kv_mount", &self.kv_mount)
            .field("kv_path", &self.kv_path)
            .finish()
    }
}

#[derive(Serialize)]
struct EncryptSeedRequest<'a> {
    plaintext: &'a str,
}

#[derive(Deserialize)]
struct DecryptSeedResponse {
    data: DecryptSeedData,
}

#[derive(Deserialize)]
struct DecryptSeedData {
    plaintext: Zeroizing<String>,
}

pub struct OpenBaoBundleSigner {
    http: Client,
    address: String,
    auth: BlockingTokenSource,
    transit_mount: String,
    ed25519_key: String,
    wrapping_key: String,
    kv_mount: String,
    kv_path: String,
}

impl fmt::Debug for OpenBaoBundleSigner {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("OpenBaoBundleSigner")
            .field("address", &self.address)
            .field("token", &"<redacted>")
            .field("transit_mount", &self.transit_mount)
            .field("ed25519_key", &self.ed25519_key)
            .field("wrapping_key", &self.wrapping_key)
            .field("kv_mount", &self.kv_mount)
            .field("kv_path", &self.kv_path)
            .finish()
    }
}

impl OpenBaoBundleSigner {
    /// Connects and, per `mode`, provisions or verifies the signer objects.
    /// Under the production checks `main.rs` passes [`InitMode::VerifyOnly`].
    pub fn initialize(config: OpenBaoSignerConfig, mode: InitMode) -> Result<Self, SignerError> {
        let address = openbao_auth::validate_address(&config.address, config.environment)
            .map_err(|_| SignerError::Configuration)?;
        if !valid_identifier(&config.transit_mount)
            || !valid_identifier(&config.ed25519_key)
            || !valid_identifier(&config.wrapping_key)
            || !valid_identifier(&config.kv_mount)
            || !valid_path(&config.kv_path)
        {
            return Err(SignerError::Configuration);
        }
        let http = openbao_auth::blocking_http(config.ca_file.as_deref())
            .map_err(|_| SignerError::Configuration)?;
        let auth = BlockingTokenSource::with_http(http.clone(), address.clone(), config.credential)
            .map_err(|_| SignerError::Configuration)?;
        let signer = Self {
            http,
            address,
            auth,
            transit_mount: config.transit_mount,
            ed25519_key: config.ed25519_key,
            wrapping_key: config.wrapping_key,
            kv_mount: config.kv_mount,
            kv_path: config.kv_path,
        };
        match mode {
            InitMode::Provision => {
                signer.ensure_mount(&signer.transit_mount.clone(), "transit", None)?;
                signer.ensure_mount(&signer.kv_mount.clone(), "kv", Some("2"))?;
                signer.ensure_transit_key(&signer.ed25519_key.clone(), "ed25519")?;
                signer.ensure_transit_key(&signer.wrapping_key.clone(), "aes256-gcm96")?;
                signer.ensure_wrapped_seed()?;
            }
            InitMode::VerifyOnly => signer.verify_provisioned()?,
        }
        Ok(signer)
    }

    /// Ruling 1: every read the serving policy grants, in the order bundle
    /// signing needs them.  A `400`/`403`/`404` names the object; a
    /// transport failure stays a transport failure (OpenBao down is not
    /// "not provisioned").
    fn verify_provisioned(&self) -> Result<(), SignerError> {
        let not_provisioned = |object: &'static str, name: String| {
            move |error: SignerError| match error {
                SignerError::HttpStatus(status @ (400 | 403 | 404)) => {
                    SignerError::NotProvisioned {
                        object,
                        name: name.clone(),
                        status,
                    }
                }
                other => other,
            }
        };
        let key_path = format!("{}/keys/{}", self.transit_mount, self.ed25519_key);
        let key = self
            .json(Method::GET, &key_path, None)
            .map_err(not_provisioned("transit Ed25519 key", key_path.clone()))?;
        if key
            .get("data")
            .and_then(|data| data.get("type"))
            .and_then(Value::as_str)
            != Some("ed25519")
        {
            return Err(SignerError::NotProvisioned {
                object: "transit Ed25519 key (wrong type)",
                name: key_path,
                status: 200,
            });
        }
        self.ed25519_public_key()
            .map_err(not_provisioned("transit Ed25519 key", key_path))?;
        let seed_path = self.kv_data_path();
        self.stored_ciphertext()
            .map_err(not_provisioned("wrapped ML-DSA seed", seed_path.clone()))?
            .ok_or(SignerError::NotProvisioned {
                object: "wrapped ML-DSA seed",
                name: seed_path,
                status: 404,
            })?;
        let wrap_path = format!("{}/decrypt/{}", self.transit_mount, self.wrapping_key);
        self.unwrapped_seed()
            .map_err(not_provisioned("transit wrapping key", wrap_path))?;
        Ok(())
    }

    fn request(
        &self,
        method: Method,
        path: &str,
        token: &str,
    ) -> Result<reqwest::blocking::RequestBuilder, SignerError> {
        Ok(self
            .http
            .request(method, format!("{}/v1/{path}", self.address))
            .header("X-Vault-Token", openbao_auth::sensitive_header(token)?))
    }

    /// A JSON request; on `403` with an AppRole the token is replaced once
    /// and the request re-sent once (the body is re-serialized from the
    /// same value, so it is replayable).  The transit ENCRYPT body is not
    /// sent through here: see [`Self::send_serialized`].
    fn send(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Zeroizing<Vec<u8>>, SignerError> {
        let serialize = || {
            body.as_ref()
                .map(|body| {
                    serde_json::to_vec(body)
                        .map(Zeroizing::new)
                        .map_err(|_| SignerError::InvalidResponse)
                })
                .transpose()
        };
        let token = self.auth.token()?;
        match self.send_with(method.clone(), path, serialize()?, &token) {
            Err(SignerError::HttpStatus(403)) if self.auth.can_relogin() => {
                eprintln!("event=openbao_relogin reason=forbidden client=signer");
                // Only the refused token is dropped: concurrent 403s on the
                // same token share one re-login (review fix round 1).
                self.auth.invalidate_if(&token);
                let token = self.auth.token()?;
                self.send_with(method, path, serialize()?, &token)
            }
            other => other,
        }
    }

    /// Exactly one attempt.  The encrypt body (base64 ML-DSA seed) is handed
    /// over as a non-replayable zeroizing reader, so a `403` there is NOT
    /// retried after a re-login: it stays fail-closed (README "Low notes";
    /// only `openbao-provision` encrypts, with a static provisioning token).
    fn send_serialized(
        &self,
        method: Method,
        path: &str,
        body: Option<Zeroizing<Vec<u8>>>,
    ) -> Result<Zeroizing<Vec<u8>>, SignerError> {
        let token = self.auth.token()?;
        self.send_with(method, path, body, &token)
    }

    fn send_with(
        &self,
        method: Method,
        path: &str,
        body: Option<Zeroizing<Vec<u8>>>,
        token: &str,
    ) -> Result<Zeroizing<Vec<u8>>, SignerError> {
        let request = self.request(method, path, token)?;
        // The serialized body (it carries the base64 ML-DSA seed on encrypt)
        // is handed to reqwest as a reader over the zeroizing buffer rather
        // than copied into a plain Vec (re-review note, 2026-11-26): reqwest
        // reads it into its own transport buffers, which are outside the
        // erasure guarantee, and our allocation is wiped when the reader drops.
        let request = match body {
            Some(body) => {
                let length = u64::try_from(body.len()).map_err(|_| SignerError::InvalidResponse)?;
                request
                    .header(reqwest::header::CONTENT_TYPE, "application/json")
                    .body(reqwest::blocking::Body::sized(
                        std::io::Cursor::new(ZeroizingBody(body)),
                        length,
                    ))
            }
            None => request,
        };
        let response = request.send().map_err(map_transport)?;
        if !response.status().is_success() {
            return Err(SignerError::HttpStatus(response.status().as_u16()));
        }
        if response
            .content_length()
            .is_some_and(|length| length > MAX_RESPONSE_BYTES as u64)
        {
            return Err(SignerError::InvalidResponse);
        }
        let mut bytes = Zeroizing::new(Vec::new());
        response
            .take((MAX_RESPONSE_BYTES + 1) as u64)
            .read_to_end(&mut bytes)
            .map_err(|_| SignerError::Transport)?;
        if bytes.len() > MAX_RESPONSE_BYTES {
            return Err(SignerError::InvalidResponse);
        }
        Ok(bytes)
    }

    fn json(&self, method: Method, path: &str, body: Option<Value>) -> Result<Value, SignerError> {
        let bytes = self.send(method, path, body)?;
        if bytes.iter().all(u8::is_ascii_whitespace) {
            return Ok(Value::Null);
        }
        serde_json::from_slice(bytes.as_slice()).map_err(|_| SignerError::InvalidResponse)
    }

    fn ensure_mount(
        &self,
        mount: &str,
        kind: &str,
        kv_version: Option<&str>,
    ) -> Result<(), SignerError> {
        let mounts = self.json(Method::GET, "sys/mounts", None)?;
        if mounts.get(format!("{mount}/")).is_some() {
            return Ok(());
        }
        let mut body = json!({ "type": kind });
        if let Some(version) = kv_version {
            body["options"] = json!({ "version": version });
        }
        self.json(Method::POST, &format!("sys/mounts/{mount}"), Some(body))?;
        Ok(())
    }

    fn ensure_transit_key(&self, name: &str, kind: &str) -> Result<(), SignerError> {
        let path = format!("{}/keys/{name}", self.transit_mount);
        match self.json(Method::GET, &path, None) {
            Ok(_) => Ok(()),
            Err(SignerError::HttpStatus(404)) => self
                .json(Method::POST, &path, Some(json!({ "type": kind })))
                .map(|_| ()),
            Err(error) => Err(error),
        }
    }

    fn kv_data_path(&self) -> String {
        format!("{}/data/{}", self.kv_mount, self.kv_path)
    }

    fn stored_ciphertext(&self) -> Result<Option<String>, SignerError> {
        match self.json(Method::GET, &self.kv_data_path(), None) {
            Ok(response) => {
                let ciphertext = response
                    .get("data")
                    .and_then(|data| data.get("data"))
                    .and_then(|data| data.get("ciphertext"))
                    .and_then(Value::as_str)
                    .ok_or(SignerError::InvalidResponse)?;
                validate_ciphertext(ciphertext)?;
                Ok(Some(ciphertext.to_owned()))
            }
            Err(SignerError::HttpStatus(404)) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Provisioning only.  OpenBao answers `sys/mounts` before a new KV v2
    /// store is usable: until its background upgrade ends, every request gets
    /// `400` "Upgrading from non-versioned to versioned data".  Measured
    /// 2026-12-21 on OpenBao 2.4.0 with raft storage: 26 of 200 new stores on
    /// a slow CPU, 95 ms at most (never seen on the in-memory dev server).
    /// It failed `openbao-provision` on a loaded machine.  Only this read is
    /// repeated: it changes nothing, and once it answers, the seed is
    /// encrypted and stored exactly once.  A `400` that lasts is reported.
    fn stored_ciphertext_when_ready(&self, limit: Duration) -> Result<Option<String>, SignerError> {
        let started = Instant::now();
        loop {
            match self.stored_ciphertext() {
                Err(SignerError::HttpStatus(400)) if started.elapsed() < limit => {
                    thread::sleep(KV_READY_PAUSE);
                }
                other => return other,
            }
        }
    }

    fn ensure_wrapped_seed(&self) -> Result<(), SignerError> {
        if self.stored_ciphertext_when_ready(KV_READY_LIMIT)?.is_some() {
            return Ok(());
        }
        let mut seed = Zeroizing::new([0_u8; 32]);
        OsRng.fill_bytes(seed.as_mut());
        let ciphertext = self.encrypt_seed(&seed)?;
        let create = self.json(
            Method::POST,
            &self.kv_data_path(),
            Some(json!({
                "options": { "cas": 0 },
                "data": { "ciphertext": ciphertext },
            })),
        );
        match create {
            Ok(_) => Ok(()),
            Err(SignerError::HttpStatus(400 | 409)) => {
                self.stored_ciphertext()?
                    .ok_or(SignerError::InvalidResponse)?;
                Ok(())
            }
            Err(error) => Err(error),
        }
    }

    fn encrypt_seed(&self, seed: &[u8; 32]) -> Result<String, SignerError> {
        let plaintext = Zeroizing::new(STANDARD.encode(seed));
        let body = Zeroizing::new(
            serde_json::to_vec(&EncryptSeedRequest {
                plaintext: plaintext.as_str(),
            })
            .map_err(|_| SignerError::Crypto)?,
        );
        let bytes = self.send_serialized(
            Method::POST,
            &format!("{}/encrypt/{}", self.transit_mount, self.wrapping_key),
            Some(body),
        )?;
        let response: Value =
            serde_json::from_slice(bytes.as_slice()).map_err(|_| SignerError::InvalidResponse)?;
        let ciphertext = response
            .get("data")
            .and_then(|data| data.get("ciphertext"))
            .and_then(Value::as_str)
            .ok_or(SignerError::InvalidResponse)?;
        validate_ciphertext(ciphertext)?;
        Ok(ciphertext.to_owned())
    }

    fn unwrapped_seed(&self) -> Result<Zeroizing<[u8; 32]>, SignerError> {
        let ciphertext = self
            .stored_ciphertext()?
            .ok_or(SignerError::InvalidResponse)?;
        let bytes = self.send(
            Method::POST,
            &format!("{}/decrypt/{}", self.transit_mount, self.wrapping_key),
            Some(json!({ "ciphertext": ciphertext })),
        )?;
        let response: DecryptSeedResponse =
            serde_json::from_slice(bytes.as_slice()).map_err(|_| SignerError::InvalidResponse)?;
        let decoded = Zeroizing::new(
            STANDARD
                .decode(response.data.plaintext.as_str())
                .map_err(|_| SignerError::InvalidResponse)?,
        );
        if decoded.len() != 32 {
            return Err(SignerError::InvalidResponse);
        }
        let mut seed = Zeroizing::new([0_u8; 32]);
        seed.copy_from_slice(&decoded);
        Ok(seed)
    }

    fn ed25519_public_key(&self) -> Result<[u8; 32], SignerError> {
        let response = self.json(
            Method::GET,
            &format!("{}/keys/{}", self.transit_mount, self.ed25519_key),
            None,
        )?;
        let keys = response
            .get("data")
            .and_then(|data| data.get("keys"))
            .and_then(Value::as_object)
            .ok_or(SignerError::InvalidResponse)?;
        let latest = keys
            .iter()
            .filter_map(|(version, value)| version.parse::<u64>().ok().map(|v| (v, value)))
            .max_by_key(|(version, _)| *version)
            .ok_or(SignerError::InvalidResponse)?
            .1;
        let encoded = latest
            .get("public_key")
            .and_then(Value::as_str)
            .ok_or(SignerError::InvalidResponse)?;
        let decoded = STANDARD
            .decode(encoded)
            .map_err(|_| SignerError::InvalidResponse)?;
        decoded
            .as_slice()
            .try_into()
            .map_err(|_| SignerError::InvalidResponse)
    }
}

impl BundleSigner for OpenBaoBundleSigner {
    fn sign(&self, msg: &[u8]) -> Result<SignerOut, SignerError> {
        let response = self.json(
            Method::POST,
            &format!("{}/sign/{}", self.transit_mount, self.ed25519_key),
            Some(json!({ "input": STANDARD.encode(msg) })),
        )?;
        let signature = response
            .get("data")
            .and_then(|data| data.get("signature"))
            .and_then(Value::as_str)
            .and_then(|value| value.rsplit(':').next())
            .ok_or(SignerError::InvalidResponse)?;
        let decoded = STANDARD
            .decode(signature)
            .map_err(|_| SignerError::InvalidResponse)?;
        let ed25519: [u8; 64] = decoded
            .as_slice()
            .try_into()
            .map_err(|_| SignerError::InvalidResponse)?;
        let seed = self.unwrapped_seed()?;
        let mldsa65 = ml_signing_key(&seed);
        let encoded = mldsa65
            .expanded_key()
            .sign_deterministic(msg, &[])
            .map_err(|_| SignerError::Crypto)?
            .encode();
        let mut mldsa65_signature = [0_u8; 3309];
        mldsa65_signature.copy_from_slice(encoded.as_slice());
        Ok(SignerOut {
            ed25519,
            mldsa65: mldsa65_signature,
        })
    }

    fn public_keys(&self) -> Result<SignerPublicKeys, SignerError> {
        let ed25519 = self.ed25519_public_key()?;
        let seed = self.unwrapped_seed()?;
        let mldsa65 = ml_signing_key(&seed);
        let encoded = mldsa65.verifying_key().encode();
        let mut mldsa65_public = [0_u8; 1952];
        mldsa65_public.copy_from_slice(encoded.as_slice());
        Ok(SignerPublicKeys {
            ed25519,
            mldsa65: mldsa65_public,
        })
    }
}

fn map_transport(error: reqwest::Error) -> SignerError {
    if error.is_timeout() {
        SignerError::Timeout
    } else {
        SignerError::Transport
    }
}

fn validate_ciphertext(ciphertext: &str) -> Result<(), SignerError> {
    if ciphertext.starts_with("vault:v")
        && ciphertext.len() <= MAX_CIPHERTEXT_BYTES
        && ciphertext
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b':' | b'+' | b'/' | b'='))
    {
        Ok(())
    } else {
        Err(SignerError::InvalidResponse)
    }
}

fn valid_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 63
        && value.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_')
        })
}

fn valid_path(value: &str) -> bool {
    !value.is_empty() && value.len() <= 128 && value.split('/').all(valid_identifier)
}

/// Read-only view of a zeroizing request body for `reqwest::blocking::Body`.
struct ZeroizingBody(Zeroizing<Vec<u8>>);

impl AsRef<[u8]> for ZeroizingBody {
    fn as_ref(&self) -> &[u8] {
        self.0.as_slice()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::openbao_auth::stub::Stub;

    /// A fresh OpenBao whose KV store answers `400` to the first `upgrading`
    /// reads, as a new KV v2 mount does.
    fn fresh_openbao(mut upgrading: usize) -> Stub {
        Stub::start(
            move |request| match (request.method.as_str(), request.path.as_str()) {
                ("GET", "sys/mounts") => (200, "{}".into()),
                ("GET", "kv/data/certsvc/seed") if upgrading > 0 => {
                    upgrading -= 1;
                    (
                        400,
                        r#"{"errors":["Upgrading from non-versioned to versioned data."]}"#.into(),
                    )
                }
                ("GET", _) => (404, r#"{"errors":[]}"#.into()),
                ("POST", "transit/encrypt/wrap") => {
                    (200, r#"{"data":{"ciphertext":"vault:v1:AAAA"}}"#.into())
                }
                _ => (200, "{}".into()),
            },
        )
    }

    fn config(stub: &Stub) -> OpenBaoSignerConfig {
        OpenBaoSignerConfig {
            address: stub.url(),
            credential: Credential::Static("test-token".into()),
            ca_file: None,
            environment: Environment::Test,
            transit_mount: "transit".into(),
            ed25519_key: "sign".into(),
            wrapping_key: "wrap".into(),
            kv_mount: "kv".into(),
            kv_path: "certsvc/seed".into(),
        }
    }

    #[test]
    fn provisioning_waits_for_a_new_kv_store_and_stores_one_seed() {
        let stub = fresh_openbao(3);
        OpenBaoBundleSigner::initialize(config(&stub), InitMode::Provision).unwrap();
        let sent = |method: &str, path: &str| {
            stub.requests()
                .iter()
                .filter(|request| request.method == method && request.path == path)
                .count()
        };
        assert_eq!(sent("GET", "kv/data/certsvc/seed"), 4);
        assert_eq!(sent("POST", "transit/encrypt/wrap"), 1);
        assert_eq!(sent("POST", "kv/data/certsvc/seed"), 1);
    }

    #[test]
    fn a_lasting_400_is_reported_and_nothing_is_stored() {
        let stub = fresh_openbao(0);
        let signer = OpenBaoBundleSigner::initialize(config(&stub), InitMode::Provision).unwrap();
        let broken = fresh_openbao(usize::MAX);
        let signer = OpenBaoBundleSigner {
            address: broken.url(),
            ..signer
        };
        assert_eq!(
            signer.stored_ciphertext_when_ready(Duration::from_millis(120)),
            Err(SignerError::HttpStatus(400))
        );
        assert!(broken.count("kv/data/certsvc/seed") >= 2);
        assert_eq!(broken.count("transit/encrypt/wrap"), 0);
    }

    #[test]
    fn a_serving_start_reports_a_400_at_once() {
        let public = STANDARD.encode(
            EdSigningKey::from_bytes(&[7; 32])
                .verifying_key()
                .as_bytes(),
        );
        let stub = Stub::start(move |request| match request.path.as_str() {
            "transit/keys/sign" => (
                200,
                json!({ "data": { "type": "ed25519", "latest_version": 1,
                    "keys": { "1": { "public_key": public } } } })
                .to_string(),
            ),
            _ => (400, "{}".into()),
        });
        let error = OpenBaoBundleSigner::initialize(config(&stub), InitMode::VerifyOnly)
            .err()
            .unwrap();
        assert!(matches!(
            error,
            SignerError::NotProvisioned { status: 400, .. }
        ));
        assert_eq!(stub.count("kv/data/certsvc/seed"), 1);
    }
}
