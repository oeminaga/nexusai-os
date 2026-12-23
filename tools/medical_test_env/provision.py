#!/usr/bin/env python3
"""Provision the host-side medical mTLS test environment.

Generates (or reuses) the cryptographic material the four TLS 1.3 medical
listeners (FHIR 8443 / MLLP 2575 / DICOM 11112 / IEEE 11073 11073) require,
and stages it into an encrypted EFS2 virtio-blk image that the kernel mounts
at boot:

  device.crt + device_tls_key.pem
                             self-signed X.509 PEM for the Ed25519 seed S and
                             its PKCS#8 key; build-embedded as the device TLS
                             identity via NEXUSAI_TLS_CERT_PEM_PATH /
                             NEXUSAI_TLS_KEY_PEM_PATH (KEYS-5, 2026-09-29) —
                             no longer staged as /etc/miot/device.crt.
  /etc/zt_client_pins.bin    signed ZTPN pin manifest (tls_pinfile.rs wire
                             format) pinning SHA-256(client cert DER),
                             signed with the pin-manifest key; verified
                             against slot 0xD605 (KEYS-6).
  /etc/agentic/medical/medstream.conf
                             the saved operator switch with `fhir=on` (remote
                             reads of kept patient data); listeners stay off.
  /etc/zt_cert_scopes.bin    unsigned 40-byte scope records (session.rs):
                             32-byte cert hash + 8-byte BE scope mask.
                             0xD0000 = SCOPE_FHIR_READ | SCOPE_FHIR_GRAPHQL |
                             SCOPE_DICOM_QUERY.

All private material stays under .state/medical_test_env/ (gitignored via
`.state/`).  Nothing private is printed to stdout/stderr.

Idempotent: existing material is reused on re-run; the disk image is only
rebuilt when an input is newer than the image.  `--regen` wipes the state
directory and starts over.
"""

from __future__ import annotations

import argparse
import datetime
import hashlib
import os
import pathlib
import shutil
import struct
import subprocess
import sys

REPO_ROOT = pathlib.Path(__file__).resolve().parents[2]
sys.path.insert(0, str(REPO_ROOT / "tools"))
STATE_DIR = REPO_ROOT / ".state" / "medical_test_env"
STAGING_DIR = STATE_DIR / "staging"
FS_KEY_SEED = REPO_ROOT / ".state" / "fs_key_seed.bin"
STAGE_TOOL = REPO_ROOT / "tools" / "stage_nexusai_fs_image.py"

DEVICE_SEED = STATE_DIR / "device_seed.bin"  # 32-byte Ed25519 seed S (PRIVATE)
DEVICE_SEED_HEX = STATE_DIR / "device_seed.hex"  # for NEXUSAI_OTA_TRUSTED_PUBKEY
DEVICE_CRT = STATE_DIR / "device.crt"
PIN_SIGNING_SEED = STATE_DIR / "pin_signing_seed.bin"  # Ed25519 seed of the pin-manifest signer (PRIVATE)
PIN_VERIFY_PUB_HEX = STATE_DIR / "pin_verify_pub.hex"  # → NEXUSAI_PIN_VERIFY_PUBKEY (slot 0xD605)
DEVICE_TLS_KEY = STATE_DIR / "device_tls_key.pem"  # PKCS#8 of seed S (PRIVATE) → NEXUSAI_TLS_KEY_PEM_PATH
DEVICE_P256_TLS_KEY = STATE_DIR / "device_tls_key_p256.pem"  # PRIVATE, --tls-alg p256
DEVICE_P256_CRT = STATE_DIR / "device_p256.crt"
DEVICE_MLDSA_TLS_KEY = STATE_DIR / "device_tls_key_mldsa65.pem"
DEVICE_MLDSA_CRT = STATE_DIR / "device_mldsa65.crt"
PIN_MLDSA_KEY = STATE_DIR / "pin_signing_mldsa65.pem"  # PRIVATE; raw .pub is the build anchor
CLIENT_KEY = STATE_DIR / "client.key"  # PRIVATE ML-DSA-65 PKCS#8
CLIENT_CRT = STATE_DIR / "client.crt"
# A second pinned client WITHOUT the DICOM query scope (2026-12-12): the
# C-FIND refusal (0124H) needs a client that may connect but may not query.
CLIENT2_KEY = STATE_DIR / "client_noquery.key"  # PRIVATE ML-DSA-65 PKCS#8
CLIENT2_CRT = STATE_DIR / "client_noquery.crt"
# E2E_SMART=1 (`make test-smart`, 2026-12-23): two more clients that may read
# patient data - the second app the hospital's settings file names, and one it
# does not name.  client.crt is the first app.
SMART_CLIENTS = ("smart_station", "smart_unlisted")
PINS_BIN = STATE_DIR / "zt_client_pins.bin"
SCOPES_BIN = STATE_DIR / "zt_cert_scopes.bin"
SCOPES_SIG = STATE_DIR / "zt_cert_scopes.bin.sig"
IMAGE = STATE_DIR / "medical-test.img"

# session.rs scope bits: SCOPE_FHIR_READ (0x10000) | SCOPE_FHIR_GRAPHQL (0x40000).
SCOPE_FHIR_READ = 0x10000
SCOPE_FHIR_GRAPHQL = 0x40000
SCOPE_DICOM_QUERY = 0x80000  # session.rs: C-FIND on the DICOM listener
# fhir.rs: patient data over FHIR (Patient / Encounter / Observation /
# ServiceRequest).  The second client (client_noquery) gets neither this nor
# the DICOM query scope, so the suites can prove both are refused without it.
SCOPE_FHIR_PATIENT_READ = 0x100000
SCOPE_MASK = (
    SCOPE_FHIR_READ | SCOPE_FHIR_GRAPHQL | SCOPE_DICOM_QUERY | SCOPE_FHIR_PATIENT_READ
)  # 0x1D0000

# tls_pinfile.rs ZTPN wire format constants.
PIN_MAGIC = b"ZTPN"
PIN_FORMAT_VERSION = 2
PIN_MONOTONIC_COUNTER = 1  # fresh image per boot: counter baseline is 0


def fail(msg: str) -> "SystemExit":
    return SystemExit(f"provision: error: {msg}")


def load_crypto():
    try:
        from cryptography import x509
        from cryptography.hazmat.primitives import serialization
        from cryptography.hazmat.primitives.asymmetric.ed25519 import (
            Ed25519PrivateKey,
        )
        from cryptography.x509.oid import NameOID
    except ImportError:
        raise fail(
            "the 'cryptography' package is required — install it into the "
            "project venv: .venv/bin/pip install cryptography"
        )
    return x509, serialization, Ed25519PrivateKey, NameOID


def ensure_fs_key_seed() -> None:
    # Mirrors the Makefile test-cli pattern: generate the provisioned FS key
    # seed once so the kernel (build-time env) and the staged image agree.
    if not FS_KEY_SEED.exists():
        FS_KEY_SEED.parent.mkdir(parents=True, exist_ok=True)
        FS_KEY_SEED.write_bytes(os.urandom(32))


def make_self_signed_cert(x509, NameOID, key, common_name: str, days: int = 3650, hash_alg=None):
    now = datetime.datetime.now(datetime.timezone.utc)
    name = x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, common_name)])
    return (
        x509.CertificateBuilder()
        .subject_name(name)
        .issuer_name(name)
        .public_key(key.public_key())
        .serial_number(x509.random_serial_number())
        .not_valid_before(now - datetime.timedelta(days=1))
        .not_valid_after(now + datetime.timedelta(days=days))
        .sign(key, algorithm=hash_alg)  # Ed25519: hash_alg=None
    )


def write_file_mode_600(path: pathlib.Path, data: bytes) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(data)
    os.chmod(path, 0o600)


def make_mldsa_identity(key_path: pathlib.Path, cert_path: pathlib.Path, common_name: str) -> None:
    """Generate an ML-DSA-65 PKCS#8 key and matching self-signed X.509 cert."""
    sys.path.insert(0, str(REPO_ROOT / "tools"))
    from sign_ota_manifest import mldsa_keygen

    mldsa_keygen(key_path, None)
    key_path.chmod(0o600)
    subprocess.run(
        [
            "openssl", "req", "-new", "-x509", "-key", str(key_path),
            "-subj", f"/CN={common_name}", "-days", "3650", "-out", str(cert_path),
        ],
        check=True,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )


def provision_keys_and_certs(regen: bool, tls_alg: str) -> None:
    x509, serialization, Ed25519PrivateKey, NameOID = load_crypto()

    if regen and STATE_DIR.exists():
        shutil.rmtree(STATE_DIR)
    STATE_DIR.mkdir(parents=True, exist_ok=True)

    if DEVICE_SEED.exists():
        seed = DEVICE_SEED.read_bytes()
        if len(seed) != 32:
            raise fail(f"{DEVICE_SEED}: expected 32 bytes, got {len(seed)}")
    else:
        seed = os.urandom(32)
        write_file_mode_600(DEVICE_SEED, seed)
        DEVICE_SEED_HEX.write_text(seed.hex() + "\n")
        os.chmod(DEVICE_SEED_HEX, 0o600)
    device_key = Ed25519PrivateKey.from_private_bytes(seed)

    if not DEVICE_CRT.exists():
        cert = make_self_signed_cert(x509, NameOID, device_key, "NexusAI Test Device")
        DEVICE_CRT.write_bytes(cert.public_bytes(serialization.Encoding.PEM))
    if not DEVICE_TLS_KEY.exists():
        write_file_mode_600(
            DEVICE_TLS_KEY,
            device_key.private_bytes(
                serialization.Encoding.PEM,
                serialization.PrivateFormat.PKCS8,
                serialization.NoEncryption(),
            ),
        )
    if tls_alg == "p256" and not (DEVICE_P256_TLS_KEY.exists() and DEVICE_P256_CRT.exists()):
        from cryptography.hazmat.primitives import hashes
        from cryptography.hazmat.primitives.asymmetric import ec

        p256_key = ec.generate_private_key(ec.SECP256R1())
        write_file_mode_600(
            DEVICE_P256_TLS_KEY,
            p256_key.private_bytes(
                serialization.Encoding.PEM,
                serialization.PrivateFormat.PKCS8,
                serialization.NoEncryption(),
            ),
        )
        p256_cert = make_self_signed_cert(
            x509, NameOID, p256_key, "NexusAI Test Device P-256", hash_alg=hashes.SHA256()
        )
        DEVICE_P256_CRT.write_bytes(p256_cert.public_bytes(serialization.Encoding.PEM))
    if not (DEVICE_MLDSA_TLS_KEY.exists() and DEVICE_MLDSA_CRT.exists()):
        make_mldsa_identity(DEVICE_MLDSA_TLS_KEY, DEVICE_MLDSA_CRT, "NexusAI Test Device ML-DSA-65")

    # OpenSSL's ML-DSA PKCS#8 support is required for both client and server.
    if not (CLIENT_KEY.exists() and CLIENT_CRT.exists()):
        make_mldsa_identity(CLIENT_KEY, CLIENT_CRT, "NexusAI Test Client ML-DSA-65")

    cert = x509.load_pem_x509_certificate(CLIENT_CRT.read_bytes())
    client_pin = hashlib.sha256(cert.public_bytes(serialization.Encoding.DER)).digest()
    if not (CLIENT2_KEY.exists() and CLIENT2_CRT.exists()):
        make_mldsa_identity(CLIENT2_KEY, CLIENT2_CRT, "NexusAI Test Client No Query")
    cert2 = x509.load_pem_x509_certificate(CLIENT2_CRT.read_bytes())
    client2_pin = hashlib.sha256(cert2.public_bytes(serialization.Encoding.DER)).digest()

    smart = os.environ.get("E2E_SMART") == "1"
    smart_pins = []
    for name in SMART_CLIENTS if smart else ():
        crt = STATE_DIR / f"{name}.crt"
        if not crt.exists():
            make_mldsa_identity(crt.with_suffix(".key"), crt, f"NexusAI Test {name}")
        cert3 = x509.load_pem_x509_certificate(crt.read_bytes())
        smart_pins.append(
            hashlib.sha256(cert3.public_bytes(serialization.Encoding.DER)).digest()
        )

    if PIN_SIGNING_SEED.exists():
        pin_seed = PIN_SIGNING_SEED.read_bytes()
        if len(pin_seed) != 32:
            raise fail(f"{PIN_SIGNING_SEED}: expected 32 bytes, got {len(pin_seed)}")
    else:
        pin_seed = os.urandom(32)
        write_file_mode_600(PIN_SIGNING_SEED, pin_seed)
    pin_key = Ed25519PrivateKey.from_private_bytes(pin_seed)
    PIN_VERIFY_PUB_HEX.write_text(
        pin_key.public_key()
        .public_bytes(serialization.Encoding.Raw, serialization.PublicFormat.Raw)
        .hex()
        + "\n"
    )
    if not PIN_MLDSA_KEY.exists():
        from sign_ota_manifest import mldsa_keygen

        mldsa_keygen(PIN_MLDSA_KEY, None)
        PIN_MLDSA_KEY.chmod(0o600)
    pin_public_path = PIN_MLDSA_KEY.with_suffix(".pub")
    if not pin_public_path.exists():
        public_der = subprocess.check_output(
            ["openssl", "pkey", "-in", str(PIN_MLDSA_KEY), "-pubout", "-outform", "DER"],
            stderr=subprocess.DEVNULL,
        )
        if len(public_der) < 1952:
            raise fail("OpenSSL returned a truncated ML-DSA-65 public key")
        pin_public_path.write_bytes(public_der[-1952:])

    # ZTPN v2: versioned body || Ed25519 || ML-DSA-65 over the same body.
    from sign_ota_manifest import mldsa_sign

    body = (
        PIN_MAGIC
        + bytes([PIN_FORMAT_VERSION])
        + b"\x00" * 3
        + struct.pack("<Q", PIN_MONOTONIC_COUNTER)
        + struct.pack("<I", 2 + len(smart_pins))
        + client_pin
        + client2_pin
        + b"".join(smart_pins)
    )
    signature = pin_key.sign(body) + mldsa_sign(PIN_MLDSA_KEY, body)
    write_file_mode_600(PINS_BIN, body + signature)

    write_file_mode_600(
        SCOPES_BIN,
        client_pin
        + struct.pack(">Q", SCOPE_MASK)
        + client2_pin
        + struct.pack(">Q", SCOPE_MASK & ~SCOPE_DICOM_QUERY & ~SCOPE_FHIR_PATIENT_READ)
        + b"".join(p + struct.pack(">Q", SCOPE_MASK) for p in smart_pins),
    )
    sys.path.insert(0, str(REPO_ROOT / "tools"))
    import sign_config

    SCOPES_SIG.write_bytes(
        sign_config.sign_detached(
            SCOPES_BIN.read_bytes(),
            "/etc/zt_cert_scopes.bin",
            3,
            int(datetime.datetime.now().timestamp()),
            pin_key,
            PIN_MLDSA_KEY,
        )
    )

    shutil.rmtree(STAGING_DIR / "etc" / "miot", ignore_errors=True)
    (STAGING_DIR / "etc").mkdir(parents=True, exist_ok=True)
    shutil.copyfile(PINS_BIN, STAGING_DIR / "etc" / "zt_client_pins.bin")
    shutil.copyfile(SCOPES_BIN, STAGING_DIR / "etc" / "zt_cert_scopes.bin")
    shutil.copyfile(SCOPES_SIG, STAGING_DIR / "etc" / "zt_cert_scopes.bin.sig")
    # Remote FHIR reads of kept patient data are OFF on every device until an
    # Admin signs in at the console (`medstream enable fhir`, UCF AC-015).  The
    # default e2e build has no lab sign-in, so the test image carries the saved
    # switch already on - the script channels stay off (not named = off).
    # `make test-medstream` turns it off and on again at the console.
    medical = STAGING_DIR / "etc" / "agentic" / "medical"
    medical.mkdir(parents=True, exist_ok=True)
    conf = medical / "medstream.conf"
    if not conf.exists() or conf.read_text() != "fhir=on\nend\n":
        conf.write_text("fhir=on\nend\n")
    # The vendor's permission for the agent to change those switches is a
    # SIGNED file (ConfigVerify role; the lab reuses the pin signer's keys
    # for that role, run_e2e.sh bakes them).  Default runs stage the body
    # with NO signature - it must count for nothing; E2E_MEDSTREAM_AGENT=1
    # stages the signature too.
    agent_conf = medical / "medstream_agent.conf"
    agent_sig = medical / "medstream_agent.conf.sig"
    body = b"agent-switch=on\nend\n"
    if not agent_conf.exists() or agent_conf.read_bytes() != body:
        agent_conf.write_bytes(body)
    if os.environ.get("E2E_MEDSTREAM_AGENT") == "1":
        if not agent_sig.exists():
            agent_sig.write_bytes(
                sign_config.sign_detached(
                    body,
                    "/etc/agentic/medical/medstream_agent.conf",
                    sign_config.ROLE_TAGS["config"],
                    int(datetime.datetime.now().timestamp()),
                    pin_key,
                    PIN_MLDSA_KEY,
                )
            )
    elif agent_sig.exists():
        agent_sig.unlink()
        agent_conf.write_bytes(body)  # a removal alone does not restage the image

    # E2E_SMART=1: the settings files the operator uploads one after another,
    # each signed for the upload path.  The console copies them there.
    lab = STAGING_DIR / "var" / "smart-lab"
    shutil.rmtree(lab, ignore_errors=True)
    if smart:
        import smart_lab

        lab.mkdir(parents=True)
        rows = smart_lab.files(STATE_DIR, client_pin.hex(), smart_pins[0].hex())
        for counter, (name, conf_body, good) in enumerate(rows, 1):
            (lab / f"{name}.conf").write_bytes(conf_body)
            (lab / f"{name}.sig").write_bytes(
                sign_config.sign_detached(
                    conf_body if good else conf_body + b" ",
                    smart_lab.DEVICE_PATH,
                    sign_config.ROLE_TAGS["config"],
                    counter,
                    pin_key,
                    PIN_MLDSA_KEY,
                )
            )

    # E2E_DICOM_FILE_LIMIT=1: files that bring the volume near the DICOM
    # listener's file limit, so the test only stores the last ones itself.
    filler = STAGING_DIR / "var" / "fill"
    shutil.rmtree(filler, ignore_errors=True)
    if os.environ.get("E2E_DICOM_FILE_LIMIT") == "1":
        filler.mkdir(parents=True)
        for number in range(3200):
            (filler / f"{number:04d}").write_text("x")


def image_stale() -> bool:
    if not IMAGE.exists():
        return True
    image_mtime = IMAGE.stat().st_mtime
    for path in STAGING_DIR.rglob("*"):
        if path.is_file() and path.stat().st_mtime > image_mtime:
            return True
    return FS_KEY_SEED.stat().st_mtime > image_mtime


def stage_image() -> None:
    if not image_stale():
        print(f"provision: image up to date: {IMAGE}")
        return
    cmd = [
        sys.executable,
        str(STAGE_TOOL),
        "--image",
        str(IMAGE),
        "--image-size",
        os.environ.get("MEDICAL_TEST_IMAGE_SIZE", "64M"),
        "--source-dir",
        str(STAGING_DIR),
        "--guest-dir",
        "/",
        "--fs-encryption",
        "true",
        "--fs-key-persistence-strategy",
        "provisioned-hmac",
        "--fs-key-seed",
        str(FS_KEY_SEED),
    ]
    subprocess.run(cmd, check=True, cwd=REPO_ROOT)  # nosemgrep: python.lang.security.audit.dangerous-subprocess-use-tainted-env-args.dangerous-subprocess-use-tainted-env-args -- host test tool; argument list, no shell
    print(f"provision: staged {IMAGE}")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--regen",
        action="store_true",
        help="wipe .state/medical_test_env and regenerate all key material",
    )
    parser.add_argument("--tls-alg", choices=("mldsa65", "ed25519", "p256"), default="mldsa65", help="TLS identity key type; classical choices require an explicit migration build")
    args = parser.parse_args()

    ensure_fs_key_seed()
    provision_keys_and_certs(regen=args.regen, tls_alg=args.tls_alg)
    stage_image()
    print(f"provision: OK (state dir: {STATE_DIR})")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
