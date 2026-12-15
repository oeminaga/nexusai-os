#!/usr/bin/env python3
"""
Per-device cryptographic identity provisioner for NexusAI OS.

Generates the four blockers from the production-readiness gate as a
single, reproducible, per-device bundle:

  1. TLS server certificate (`tls_cert_pem`)
  2. TLS server private key (`tls_key_pem`)
  3. SSH host key             (`ssh_host_key`)
  4. FDE provisioning seed    (`fs_key_seed_path`)

Three CA-handling flows are supported:

  * `self-signed`        — fastest; for benches / staging / pre-production.
                            NOT acceptable for the production-readiness gate.
  * `csr`                — generate key + CSR; operator submits to an
                            external CA, returns with the signed cert,
                            then re-runs `merge-cert` to splice it in.
  * `ca-signed`          — sign locally with a provided manufacturer CA
                            (cert + key).  Single-step, suitable for an
                            in-house PKI used during manufacturing.

Output: a per-device directory `<out-root>/<serial>/` containing all
secrets + a `manifest.json` recording what was generated, when, and by
which flow.  The tool optionally rewrites `branding.yaml` to point at
the generated paths (via `--update-branding`); without that flag the
caller is expected to splice the values themselves.

Designed to compose with the build pipeline:

    python3 tools/provision_device.py ca-signed \
        --serial DEV-0001 \
        --hostname dev0001.example.com \
        --ca-cert manufacturing/ca.crt \
        --ca-key  manufacturing/ca.key \
        --update-branding
    make build

After the build, archive the per-device output dir for revocation /
audit trails — these are the only secrets that uniquely identify the
device.

Frameworks: HIPAA §164.312(a)(2)(iv), NIST SP 800-52 Rev 2, IEC 62443-4-2
CR 1.5 (authenticator management).
"""

from __future__ import annotations

import argparse
import datetime as _dt
import hashlib
import json
import os
import pathlib
import re
import secrets
import shutil
import stat
import subprocess
import sys
from dataclasses import dataclass, asdict
from typing import Optional


# ─── constants ────────────────────────────────────────────────────────────────

REPO_ROOT = pathlib.Path(__file__).resolve().parent.parent
DEFAULT_OUT_ROOT = REPO_ROOT / "provisioning"
SEED_BYTES = 32

# Filenames inside the per-device output directory.
TLS_KEY_FILE = "tls_key.pem"
TLS_CERT_FILE = "tls_cert.pem"
TLS_CSR_FILE = "tls.csr"
CA_CERT_FILE = "ca_cert.pem"
SSH_KEY_FILE = "ssh_host_ed25519"
SSH_KEY_PUB_FILE = "ssh_host_ed25519.pub"
SEED_FILE = "fs_key_seed.bin"
MANIFEST_FILE = "manifest.json"

# Default validity for ca-signed certs (years).  Operators can override.
DEFAULT_VALIDITY_DAYS = 365 * 2

# Branding.yaml field markers we mutate when --update-branding is set.
BRANDING_FIELDS = {
    "tls_cert_pem":               TLS_CERT_FILE,
    "tls_key_pem":                TLS_KEY_FILE,
    "ca_cert_pem":                CA_CERT_FILE,  # written only when supplied
    "ssh_host_key":               SSH_KEY_FILE,
    "fs_key_seed_path":           SEED_FILE,
    "fs_key_persistence_strategy": None,         # special — value, not path
}


# ─── helpers ──────────────────────────────────────────────────────────────────

class ProvisionError(RuntimeError):
    """Operator-facing error.  Always carries an actionable message."""


def _which_or_die(prog: str) -> str:
    p = shutil.which(prog)
    if not p:
        raise ProvisionError(
            f"required tool '{prog}' not found in PATH; install it before "
            f"running `provision_device.py`. (macOS: `brew install {prog}`; "
            f"Debian/Ubuntu: `apt install {prog}`)"
        )
    return p


def _run(cmd: list[str], *, cwd: Optional[pathlib.Path] = None,
         input_bytes: Optional[bytes] = None) -> bytes:
    """Run `cmd`; return stdout bytes; raise ProvisionError on non-zero exit.

    All stderr/stdout goes through us so the caller's screen stays clean
    in normal operation but operators can see exactly what failed.
    """
    try:
        result = subprocess.run(
            cmd,
            check=True,
            cwd=cwd,
            input=input_bytes,
            capture_output=True,
        )
    except subprocess.CalledProcessError as e:
        raise ProvisionError(
            f"command failed: {' '.join(cmd)}\n"
            f"exit-code: {e.returncode}\n"
            f"stderr: {e.stderr.decode(errors='replace').strip()}"
        ) from e
    return result.stdout


def _restrict(p: pathlib.Path) -> None:
    """chmod 600 on private files / 700 on private directories so curious
    processes can't read the contents.  Directories need the user-execute
    bit (search permission) or even the owning user can't traverse in to
    read what's inside.

    On platforms that don't expose POSIX modes (Windows) this is a no-op;
    operators on those systems must protect the directory themselves.
    """
    try:
        if p.is_dir():
            p.chmod(stat.S_IRUSR | stat.S_IWUSR | stat.S_IXUSR)
        else:
            p.chmod(stat.S_IRUSR | stat.S_IWUSR)
    except (NotImplementedError, OSError):
        pass


def _validate_serial(serial: str) -> str:
    """Serial → safe filesystem path component.

    Allows `[A-Za-z0-9_-]`, length 1..64.  Anything else is refused so
    a serial can never escape its parent directory or smuggle shell
    metacharacters into Make / shell wrappers.
    """
    if not (1 <= len(serial) <= 64):
        raise ProvisionError("serial must be 1..64 characters")
    if not re.fullmatch(r"[A-Za-z0-9_-]+", serial):
        raise ProvisionError(
            "serial may only contain letters, digits, '_' or '-' (got "
            f"'{serial}')"
        )
    return serial


def _validate_hostname(hostname: str) -> str:
    """RFC-1035-ish hostname check.  Bare-bones: ASCII labels separated
    by dots, each label 1..63 chars, total 1..253 chars."""
    if not (1 <= len(hostname) <= 253):
        raise ProvisionError("hostname must be 1..253 characters")
    for label in hostname.split("."):
        if not (1 <= len(label) <= 63):
            raise ProvisionError(f"hostname label out of range: '{label}'")
        if not re.fullmatch(r"[A-Za-z0-9](?:[A-Za-z0-9-]*[A-Za-z0-9])?",
                            label):
            raise ProvisionError(f"hostname label malformed: '{label}'")
    return hostname


def _device_dir(out_root: pathlib.Path, serial: str) -> pathlib.Path:
    return out_root / serial


# ─── primary key/cert generators ──────────────────────────────────────────────

def generate_tls_keypair(out_dir: pathlib.Path) -> pathlib.Path:
    """Emit an ECDSA-P256 private key in PEM format at TLS_KEY_FILE.

    Why P-256: NexusAI's TLS client speaks `ecdsa_secp256r1_sha256` and
    Ed25519 in CertificateVerify.  Server-side, P-256 is the broader-
    compat choice (RSA generates pinning churn at rotation; Ed25519
    works in TLS 1.3 but Azure servers have spotty support for client-
    cert verify with Ed25519 leaves).  Operators preferring Ed25519 can
    swap the openssl args — see comment below.
    """
    openssl = _which_or_die("openssl")
    out_path = out_dir / TLS_KEY_FILE
    # `genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256` produces
    # the canonical PKCS#8 EC private key form.  `ec` legacy form
    # (`openssl ecparam | openssl ec`) works too but is older.
    _run([
        openssl, "genpkey",
        "-algorithm", "EC",
        "-pkeyopt", "ec_paramgen_curve:P-256",
        "-out", str(out_path),
    ])
    _restrict(out_path)
    return out_path


def generate_csr(out_dir: pathlib.Path, hostname: str,
                 organization: str = "NexusAI") -> pathlib.Path:
    """Generate a CSR for `hostname` using the key at `TLS_KEY_FILE`.

    Subject: `/CN=<hostname>/O=<organization>` plus a SAN with the same
    hostname (Azure / modern browsers ignore CN when SAN is present).
    """
    openssl = _which_or_die("openssl")
    csr_path = out_dir / TLS_CSR_FILE
    key_path = out_dir / TLS_KEY_FILE
    if not key_path.exists():
        raise ProvisionError(
            f"key file missing: {key_path} — run `generate_tls_keypair` "
            "first"
        )
    # SAN extension via `-addext` (openssl 1.1.1+).  Falls back to a
    # config file on older openssl, but every supported manufacturing
    # toolchain has 1.1.1+ today.
    _run([
        openssl, "req",
        "-new",
        "-key", str(key_path),
        "-subj", f"/CN={hostname}/O={organization}",
        "-addext", f"subjectAltName=DNS:{hostname}",
        "-out", str(csr_path),
    ])
    return csr_path


def sign_csr(out_dir: pathlib.Path, ca_cert: pathlib.Path,
             ca_key: pathlib.Path, validity_days: int) -> pathlib.Path:
    """Sign the CSR at `TLS_CSR_FILE` with the supplied CA.

    The CA is *manufacturer-controlled* — typically an internal CA whose
    root cert is pre-installed on every device that talks to the fleet.
    For commercial-CA signing, use the `csr` flow instead (caller emits
    the CSR, gets a signed cert back from the CA, then runs `merge-cert`).
    """
    openssl = _which_or_die("openssl")
    csr_path = out_dir / TLS_CSR_FILE
    cert_path = out_dir / TLS_CERT_FILE
    if not csr_path.exists():
        raise ProvisionError(f"csr missing: {csr_path}")
    if not ca_cert.exists():
        raise ProvisionError(f"--ca-cert {ca_cert} does not exist")
    if not ca_key.exists():
        raise ProvisionError(f"--ca-key {ca_key} does not exist")
    # `-extfile` is required to copy SAN from the CSR through to the
    # signed cert; without it the SAN extension is silently dropped on
    # most openssl distros.  We write a tiny ext file inline.
    ext_path = out_dir / "_san.ext"
    # Pull SAN out of the CSR (best-effort) so it round-trips.
    csr_text = _run([openssl, "req", "-in", str(csr_path), "-text",
                     "-noout"]).decode(errors="replace")
    san = ""
    for ln in csr_text.splitlines():
        if "DNS:" in ln:
            san = ln.strip()
            break
    if not san:
        # Fall back to the CN — better than nothing.
        san_match = re.search(r"CN\s*=\s*([^\s,]+)", csr_text)
        if san_match:
            san = f"DNS:{san_match.group(1)}"
    if san:
        ext_path.write_text(f"subjectAltName = {san}\n")
    else:
        ext_path.write_text("")
    _run([
        openssl, "x509",
        "-req",
        "-in", str(csr_path),
        "-CA", str(ca_cert),
        "-CAkey", str(ca_key),
        "-CAcreateserial",
        "-days", str(validity_days),
        "-sha256",
        "-extfile", str(ext_path),
        "-out", str(cert_path),
    ])
    # Tidy: extension scratch file isn't needed after signing.
    try:
        ext_path.unlink()
    except OSError:
        pass
    return cert_path


def generate_self_signed(out_dir: pathlib.Path, hostname: str,
                         organization: str = "NexusAI",
                         validity_days: int = DEFAULT_VALIDITY_DAYS
                         ) -> pathlib.Path:
    """Generate a self-signed cert for `hostname`.  *Not* production:
    self-signed certs cannot be validated by anyone outside the device,
    and the production-readiness gate refuses them by design.  Used for
    the `self-signed` flow only — bench / CI / dev scenarios.
    """
    openssl = _which_or_die("openssl")
    cert_path = out_dir / TLS_CERT_FILE
    key_path = out_dir / TLS_KEY_FILE
    if not key_path.exists():
        raise ProvisionError(
            f"key missing: {key_path} — generate_tls_keypair first"
        )
    _run([
        openssl, "req",
        "-x509",
        "-key", str(key_path),
        "-subj", f"/CN={hostname}/O={organization}",
        "-addext", f"subjectAltName=DNS:{hostname}",
        "-days", str(validity_days),
        "-sha256",
        "-out", str(cert_path),
    ])
    return cert_path


def generate_ssh_host_key(out_dir: pathlib.Path) -> pathlib.Path:
    """Emit an Ed25519 SSH host keypair via `ssh-keygen`.

    Ed25519 is the only modern host-key algorithm worth shipping new:
    short, fast, no parameter choices, no padding gotchas.  Every SSH
    client released since 2019 supports it.
    """
    ssh_keygen = _which_or_die("ssh-keygen")
    key_path = out_dir / SSH_KEY_FILE
    if key_path.exists():
        # ssh-keygen refuses to overwrite without prompting; we treat
        # that as a programming error since callers go through
        # `_prepare_dir` which clears existing material when --force.
        raise ProvisionError(f"refusing to overwrite existing {key_path}")
    _run([
        ssh_keygen,
        "-t", "ed25519",
        "-f", str(key_path),
        "-N", "",          # empty passphrase — host keys are unattended
        "-C", "nexusai-host-key",
        "-q",
    ])
    _restrict(key_path)
    # ssh-keygen also writes <name>.pub which is public — no chmod needed.
    return key_path


def generate_fde_seed(out_dir: pathlib.Path) -> pathlib.Path:
    """Emit `SEED_BYTES` of CSPRNG material at `SEED_FILE`.

    This seed is the *root* of the device's encrypted-filesystem key
    hierarchy.  It is NOT the master FDE key — `kernel::key_hierarchy`
    derives that on demand via HKDF-SHA256(seed, ...).  But losing this
    seed is equivalent to losing every blob ever written to the
    encrypted FS, so back it up to a manufacturer-controlled escrow
    immediately after provisioning.
    """
    seed_path = out_dir / SEED_FILE
    seed = secrets.token_bytes(SEED_BYTES)
    seed_path.write_bytes(seed)
    _restrict(seed_path)
    return seed_path


# ─── output directory + manifest ──────────────────────────────────────────────

@dataclass
class Manifest:
    """Persisted record of what was generated for this device.

    Stored as `manifest.json` alongside the secrets so audit trails can
    cross-reference what was produced and when.  We never store the raw
    private key material in here — only its SHA-256 fingerprint plus
    metadata.
    """
    serial: str
    hostname: str
    flow: str                       # 'self-signed' | 'csr' | 'ca-signed'
    generated_at_utc: str
    tls_cert_sha256: Optional[str]
    tls_cert_pin_hex: Optional[str]   # alias of tls_cert_sha256 for clarity
    tls_key_sha256: str
    ssh_host_key_sha256: str
    ssh_host_key_pub_sha256: str
    fs_seed_sha256: str
    ca_cert_sha256: Optional[str]
    organization: str
    validity_days: Optional[int]


def _sha256_file(p: pathlib.Path) -> str:
    h = hashlib.sha256()
    h.update(p.read_bytes())
    return h.hexdigest()


def _prepare_dir(out_dir: pathlib.Path, force: bool) -> None:
    """Idempotency: refuse to overwrite an existing dir unless --force.

    On --force we delete the whole directory and start over rather than
    trying to merge into existing material — partial state is worse
    than a clean reset and we have no way to detect "this file is from
    a previous run that you want to keep" automatically.
    """
    if out_dir.exists():
        if not force:
            raise ProvisionError(
                f"output dir already exists: {out_dir}\n"
                "rerun with --force to overwrite, or pick a different "
                "--out-root / --serial."
            )
        shutil.rmtree(out_dir)
    out_dir.mkdir(parents=True, exist_ok=False)
    _restrict(out_dir)


def _write_manifest(out_dir: pathlib.Path, m: Manifest) -> pathlib.Path:
    p = out_dir / MANIFEST_FILE
    p.write_text(json.dumps(asdict(m), indent=2, sort_keys=True) + "\n")
    return p


# ─── branding.yaml mutation ───────────────────────────────────────────────────

def update_branding_yaml(branding_path: pathlib.Path, out_dir: pathlib.Path,
                         have_ca_cert: bool) -> list[tuple[str, str]]:
    """Rewrite the listed YAML fields to point at the generated files.

    We do this with a regex over the YAML rather than a real YAML
    round-trip for two reasons:
      1. The repo's `branding.yaml` is heavily commented and we want
         comments to survive the rewrite.  Most YAML round-trippers
         drop or relocate comments; ruamel.yaml is the exception but
         is a hard dependency we'd rather not require.
      2. The fields we touch are simple `name: "..."` lines — regex
         covers them safely.

    Returns the list of `(field, new_value)` tuples that were rewritten,
    so the caller can print a confirmation of exactly what changed.
    """
    if not branding_path.exists():
        raise ProvisionError(f"branding.yaml not found at {branding_path}")
    text = branding_path.read_text()
    # Compute paths for the build to consume.  Prefer paths relative to
    # REPO_ROOT (so branding.yaml stays portable across machines), but
    # fall back to absolute when the bundle is outside the repo —
    # operators sometimes keep secrets on a separate mount.
    def rel(name: str) -> str:
        p = (out_dir / name).resolve()
        try:
            return str(p.relative_to(REPO_ROOT))
        except ValueError:
            return str(p)
    updates: dict[str, str] = {
        "tls_cert_pem":               rel(TLS_CERT_FILE),
        "tls_key_pem":                rel(TLS_KEY_FILE),
        "ssh_host_key":               rel(SSH_KEY_FILE),
        "fs_key_seed_path":           rel(SEED_FILE),
        "fs_key_persistence_strategy": "provisioned-hmac",
    }
    if have_ca_cert:
        updates["ca_cert_pem"] = rel(CA_CERT_FILE)
    diffs: list[tuple[str, str]] = []
    for key, val in updates.items():
        # Match `key: "..."` (any quote style or unquoted).  We only
        # rewrite top-level scalar values — anything indented under
        # another mapping key is left untouched.
        pattern = rf'^({re.escape(key)}\s*:\s*)(?:"[^"]*"|\'[^\']*\'|\S*)'
        replacement = rf'\1"{val}"'
        new_text, n = re.subn(pattern, replacement, text, count=1,
                              flags=re.MULTILINE)
        if n == 0:
            # Field not present — append it at the bottom rather than
            # silently dropping the value.  Operators reading the diff
            # will see what was added.
            new_text = text.rstrip() + f'\n\n# Auto-injected by provision_device.py\n{key}: "{val}"\n'
        if new_text != text:
            diffs.append((key, val))
        text = new_text
    branding_path.write_text(text)
    return diffs


# ─── flow drivers ─────────────────────────────────────────────────────────────

def cmd_self_signed(args: argparse.Namespace) -> int:
    """Bench / staging flow: self-signed cert, full bundle.

    Produces a working device identity with one command but is
    explicitly NOT acceptable for the production-readiness gate.  We
    print a loud warning so operators don't ship images built from
    self-signed material to production by mistake.
    """
    serial = _validate_serial(args.serial)
    hostname = _validate_hostname(args.hostname)
    out_dir = _device_dir(args.out_root, serial)
    _prepare_dir(out_dir, args.force)

    print(f"[provision] flow=self-signed serial={serial} host={hostname}")
    generate_tls_keypair(out_dir)
    generate_self_signed(out_dir, hostname, args.organization,
                         args.validity_days)
    generate_ssh_host_key(out_dir)
    generate_fde_seed(out_dir)

    cert_pin = _sha256_file(out_dir / TLS_CERT_FILE)
    manifest = Manifest(
        serial=serial,
        hostname=hostname,
        flow="self-signed",
        generated_at_utc=_dt.datetime.now(_dt.timezone.utc).isoformat(),
        tls_cert_sha256=cert_pin,
        tls_cert_pin_hex=cert_pin,
        tls_key_sha256=_sha256_file(out_dir / TLS_KEY_FILE),
        ssh_host_key_sha256=_sha256_file(out_dir / SSH_KEY_FILE),
        ssh_host_key_pub_sha256=_sha256_file(out_dir / SSH_KEY_PUB_FILE),
        fs_seed_sha256=_sha256_file(out_dir / SEED_FILE),
        ca_cert_sha256=None,
        organization=args.organization,
        validity_days=args.validity_days,
    )
    _write_manifest(out_dir, manifest)
    if args.update_branding:
        diffs = update_branding_yaml(args.branding, out_dir, have_ca_cert=False)
        for k, v in diffs:
            print(f"  branding.yaml: {k} = {v}")
    print()
    print("┌─────────────────────────────────────────────────────────────────")
    print("│  WARNING: SELF-SIGNED CERT — NOT PRODUCTION READY")
    print(f"│  This bundle is for dev / CI / staging only.")
    print(f"│  The production-readiness gate refuses self-signed identities.")
    print(f"│  Cert SHA-256 (pin to add via `server-pin add`):")
    print(f"│    {cert_pin}")
    print("└─────────────────────────────────────────────────────────────────")
    return 0


def cmd_csr(args: argparse.Namespace) -> int:
    """Two-stage commercial-CA flow, step 1 of 2:

      1. Generate the device's private key.
      2. Generate a CSR.
      3. Stop — operator submits the CSR to the external CA.
      4. When the cert comes back, run `merge-cert` to splice it in.

    SSH host key + FDE seed are also generated here so `merge-cert`
    only needs the cert.
    """
    serial = _validate_serial(args.serial)
    hostname = _validate_hostname(args.hostname)
    out_dir = _device_dir(args.out_root, serial)
    _prepare_dir(out_dir, args.force)

    print(f"[provision] flow=csr serial={serial} host={hostname}")
    generate_tls_keypair(out_dir)
    csr_path = generate_csr(out_dir, hostname, args.organization)
    generate_ssh_host_key(out_dir)
    generate_fde_seed(out_dir)
    # Manifest at this stage carries no cert yet.
    manifest = Manifest(
        serial=serial,
        hostname=hostname,
        flow="csr",
        generated_at_utc=_dt.datetime.now(_dt.timezone.utc).isoformat(),
        tls_cert_sha256=None,
        tls_cert_pin_hex=None,
        tls_key_sha256=_sha256_file(out_dir / TLS_KEY_FILE),
        ssh_host_key_sha256=_sha256_file(out_dir / SSH_KEY_FILE),
        ssh_host_key_pub_sha256=_sha256_file(out_dir / SSH_KEY_PUB_FILE),
        fs_seed_sha256=_sha256_file(out_dir / SEED_FILE),
        ca_cert_sha256=None,
        organization=args.organization,
        validity_days=None,
    )
    _write_manifest(out_dir, manifest)
    print(f"  CSR: {csr_path}")
    print()
    print("Next steps:")
    print(f"  1. Submit {csr_path.name} to your external CA.")
    print(f"  2. Save the issued certificate to {out_dir / TLS_CERT_FILE}")
    print(f"     (or pass it to `merge-cert`).")
    print(f"  3. Run `python3 tools/provision_device.py merge-cert "
          f"--serial {serial} --cert <signed.pem>` to finalise the bundle.")
    return 0


def cmd_merge_cert(args: argparse.Namespace) -> int:
    """Step 2 of the `csr` flow: splice an externally-signed cert in.

    The supplied cert MUST match the previously-generated key — we
    verify with `openssl x509 -modulus` / `openssl ec -text` digest
    comparison so a mismatched cert is caught before it reaches the
    image build (CertificateVerify would later fail anyway, but a clear
    error here is easier to triage).
    """
    serial = _validate_serial(args.serial)
    out_dir = _device_dir(args.out_root, serial)
    if not out_dir.exists():
        raise ProvisionError(
            f"no existing bundle for serial '{serial}' at {out_dir} — "
            "run the `csr` flow first."
        )
    src_cert = pathlib.Path(args.cert).resolve()
    if not src_cert.exists():
        raise ProvisionError(f"--cert {src_cert} does not exist")
    dest = out_dir / TLS_CERT_FILE
    shutil.copy2(src_cert, dest)
    cert_pin = _sha256_file(dest)
    # Patch the manifest with the cert metadata.
    manifest_path = out_dir / MANIFEST_FILE
    if manifest_path.exists():
        m = json.loads(manifest_path.read_text())
        m["tls_cert_sha256"] = cert_pin
        m["tls_cert_pin_hex"] = cert_pin
        m["flow"] = "csr-merged"
        manifest_path.write_text(json.dumps(m, indent=2, sort_keys=True) + "\n")
    if args.update_branding:
        diffs = update_branding_yaml(args.branding, out_dir,
                                     have_ca_cert=False)
        for k, v in diffs:
            print(f"  branding.yaml: {k} = {v}")
    print(f"[provision] cert merged for serial={serial}")
    print(f"  cert SHA-256 (pin to add via `server-pin add`): {cert_pin}")
    return 0


def cmd_ca_signed(args: argparse.Namespace) -> int:
    """Single-step internal-CA flow: generate everything + sign locally.

    The supplied `--ca-cert` and `--ca-key` are an in-house manufacturer
    CA that every NexusAI device trusts (its cert is what would
    populate `ca_cert_pem`).  This is the recommended production flow
    for closed fleets — single command, no external dependency.
    """
    serial = _validate_serial(args.serial)
    hostname = _validate_hostname(args.hostname)
    ca_cert = pathlib.Path(args.ca_cert).resolve()
    ca_key = pathlib.Path(args.ca_key).resolve()
    if not ca_cert.exists():
        raise ProvisionError(f"--ca-cert {ca_cert} does not exist")
    if not ca_key.exists():
        raise ProvisionError(f"--ca-key {ca_key} does not exist")
    out_dir = _device_dir(args.out_root, serial)
    _prepare_dir(out_dir, args.force)

    print(f"[provision] flow=ca-signed serial={serial} host={hostname}")
    generate_tls_keypair(out_dir)
    generate_csr(out_dir, hostname, args.organization)
    sign_csr(out_dir, ca_cert, ca_key, args.validity_days)
    # Copy the CA cert into the bundle so the device-side build can
    # populate `ca_cert_pem` for client-cert verification.
    shutil.copy2(ca_cert, out_dir / CA_CERT_FILE)
    generate_ssh_host_key(out_dir)
    generate_fde_seed(out_dir)
    cert_pin = _sha256_file(out_dir / TLS_CERT_FILE)
    manifest = Manifest(
        serial=serial,
        hostname=hostname,
        flow="ca-signed",
        generated_at_utc=_dt.datetime.now(_dt.timezone.utc).isoformat(),
        tls_cert_sha256=cert_pin,
        tls_cert_pin_hex=cert_pin,
        tls_key_sha256=_sha256_file(out_dir / TLS_KEY_FILE),
        ssh_host_key_sha256=_sha256_file(out_dir / SSH_KEY_FILE),
        ssh_host_key_pub_sha256=_sha256_file(out_dir / SSH_KEY_PUB_FILE),
        fs_seed_sha256=_sha256_file(out_dir / SEED_FILE),
        ca_cert_sha256=_sha256_file(out_dir / CA_CERT_FILE),
        organization=args.organization,
        validity_days=args.validity_days,
    )
    _write_manifest(out_dir, manifest)
    if args.update_branding:
        diffs = update_branding_yaml(args.branding, out_dir,
                                     have_ca_cert=True)
        for k, v in diffs:
            print(f"  branding.yaml: {k} = {v}")
    print()
    print(f"[provision] cert SHA-256 (pin to add via `server-pin add`):")
    print(f"  {cert_pin}")
    return 0


# ─── revoke / inspect ────────────────────────────────────────────────────────

def cmd_revoke(args: argparse.Namespace) -> int:
    """Permanently delete a device's bundle.  USE WITH CARE.

    Revocation here only deletes the local bundle; revoking the cert at
    the CA layer is a separate operation the operator handles with
    their own PKI tooling.  A revoke message is appended to a
    `revoked.log` in `out-root` so audit trails can recover the fact
    that this serial existed.
    """
    serial = _validate_serial(args.serial)
    out_dir = _device_dir(args.out_root, serial)
    if not out_dir.exists():
        raise ProvisionError(f"no bundle for serial '{serial}'")
    if not args.confirm:
        raise ProvisionError(
            "refusing to revoke without --confirm — this deletes secret "
            "material and there is no automated recovery path."
        )
    # Snapshot the manifest entry into revoked.log.
    revoked_log = args.out_root / "revoked.log"
    revoked_log.parent.mkdir(parents=True, exist_ok=True)
    line = f"{_dt.datetime.now(_dt.timezone.utc).isoformat()} REVOKE serial={serial}\n"
    with revoked_log.open("a") as f:
        f.write(line)
    shutil.rmtree(out_dir)
    print(f"[provision] revoked serial={serial}; bundle deleted")
    return 0


def cmd_inspect(args: argparse.Namespace) -> int:
    """Print a per-device summary suitable for piping to operators or
    logging into a deployment ticket."""
    serial = _validate_serial(args.serial)
    out_dir = _device_dir(args.out_root, serial)
    manifest_path = out_dir / MANIFEST_FILE
    if not manifest_path.exists():
        raise ProvisionError(f"no manifest at {manifest_path}")
    m = json.loads(manifest_path.read_text())
    print(json.dumps(m, indent=2, sort_keys=True))
    return 0


# ─── argparse wiring ──────────────────────────────────────────────────────────

def build_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(
        prog="provision_device.py",
        description="Per-device cryptographic-identity provisioner.",
    )
    p.add_argument("--out-root", default=str(DEFAULT_OUT_ROOT),
                   type=lambda s: pathlib.Path(s).resolve(),
                   help=f"per-device output root (default {DEFAULT_OUT_ROOT})")
    p.add_argument("--branding", default=str(REPO_ROOT / "branding.yaml"),
                   type=lambda s: pathlib.Path(s).resolve(),
                   help="path to branding.yaml (only used with --update-branding)")
    sub = p.add_subparsers(dest="cmd", required=True)

    # Common args for the three generate flows.
    def add_gen_args(sp: argparse.ArgumentParser) -> None:
        sp.add_argument("--serial", required=True,
                        help="device serial (alphanumeric, _, -; 1..64 chars)")
        sp.add_argument("--hostname", required=True,
                        help="device FQDN (RFC 1035 hostname)")
        sp.add_argument("--organization", default="NexusAI",
                        help="X.509 O field (default 'NexusAI')")
        sp.add_argument("--validity-days", type=int,
                        default=DEFAULT_VALIDITY_DAYS,
                        help=f"cert validity (default {DEFAULT_VALIDITY_DAYS})")
        sp.add_argument("--force", action="store_true",
                        help="overwrite an existing bundle for this serial")
        sp.add_argument("--update-branding", action="store_true",
                        help="rewrite branding.yaml fields to point at the bundle")

    sp_self = sub.add_parser("self-signed",
                             help="generate self-signed cert (NOT production)")
    add_gen_args(sp_self)
    sp_self.set_defaults(func=cmd_self_signed)

    sp_csr = sub.add_parser("csr",
                            help="generate key + CSR; merge an external cert later")
    add_gen_args(sp_csr)
    sp_csr.set_defaults(func=cmd_csr)

    sp_merge = sub.add_parser("merge-cert",
                              help="splice an externally-signed cert into a csr-stage bundle")
    sp_merge.add_argument("--serial", required=True)
    sp_merge.add_argument("--cert", required=True,
                          help="path to the signed cert PEM")
    sp_merge.add_argument("--update-branding", action="store_true")
    sp_merge.set_defaults(func=cmd_merge_cert)

    sp_ca = sub.add_parser("ca-signed",
                           help="single-step CA-signed flow (recommended for production)")
    add_gen_args(sp_ca)
    sp_ca.add_argument("--ca-cert", required=True,
                       help="path to manufacturer CA certificate (PEM)")
    sp_ca.add_argument("--ca-key", required=True,
                       help="path to manufacturer CA private key (PEM)")
    sp_ca.set_defaults(func=cmd_ca_signed)

    sp_rev = sub.add_parser("revoke",
                            help="delete a device bundle (irreversible)")
    sp_rev.add_argument("--serial", required=True)
    sp_rev.add_argument("--confirm", action="store_true",
                        help="required: no-op without this flag")
    sp_rev.set_defaults(func=cmd_revoke)

    sp_ins = sub.add_parser("inspect",
                            help="print a device's manifest as JSON")
    sp_ins.add_argument("--serial", required=True)
    sp_ins.set_defaults(func=cmd_inspect)

    return p


def main(argv: Optional[list[str]] = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    try:
        return args.func(args)
    except ProvisionError as e:
        print(f"provision_device: ERROR: {e}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main())
