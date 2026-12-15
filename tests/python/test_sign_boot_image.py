"""HOST_ONLY pytest for tools/sign_boot_image.py (RFC 0002 v2 + PQC-4b v3
hybrid headers) and the --signed path of tools/rk3588_make_sdimage.py.

Listed in tests/python/run_python_tests.sh's HOST_ONLY_TESTS (needs
`subprocess`, `cryptography` and an OpenSSL >= 3.5 for the ML-DSA half) and
runs under plain `pytest`, like test_rk3588_sdimage.py.  The fixtures are
public-by-construction (tests/fixtures/bootimage/README.md).
"""

import hashlib
import pathlib
import struct
import subprocess
import sys

import pytest

REPO = pathlib.Path(__file__).resolve().parents[2]
FIX = REPO / "tests" / "fixtures" / "bootimage"
TOOL = REPO / "tools" / "sign_boot_image.py"
PACK = REPO / "tools" / "rk3588_make_sdimage.py"
KERNEL_OFF = 8 * 1024 * 1024
PAYLOAD = (FIX / "kernel_payload.bin").read_bytes()


def run(*a):
    return subprocess.run([sys.executable, *map(str, a)], capture_output=True, text=True)


def _openssl_has_mldsa() -> bool:
    import shutil
    exe = shutil.which("openssl")
    if exe is None:
        return False
    r = subprocess.run([exe, "list", "-signature-algorithms"], capture_output=True, text=True)
    return r.returncode == 0 and "ML-DSA-65" in r.stdout


# The v3 checks drive the ML-DSA half through OpenSSL (>= 3.5); ubuntu-24.04
# CI runners ship 3.0, so those cases skip there (the Rust host tests cover
# the same fixture with the RustCrypto verifier and never skip).
needs_mldsa = pytest.mark.skipif(not _openssl_has_mldsa(), reason="openssl >= 3.5 with ML-DSA-65 required")


def test_signing_refuses_classical_output_by_default(tmp_path):
    r = run(TOOL, "--key", tmp_path / "key.pem", "--image", tmp_path / "image.bin",
            "--kind", "kernel", "--image-version", "1", "--out", tmp_path / "boot.bin")
    assert r.returncode != 0 and "--mldsa-key" in r.stderr and "--allow-classical" in r.stderr
    r = run(REPO / "tools" / "sign_ota_manifest.py", "sign", "--key", tmp_path / "key.pem",
            "--image", tmp_path / "image.bin", "--version", "1", "--out", tmp_path / "ota.bin")
    assert r.returncode != 0 and "--mldsa-key" in r.stderr and "--allow-classical" in r.stderr


def test_verify_blob_accepts_v2_fixture():
    r = run(TOOL, "--verify-blob", FIX / "kernel_signed.bin", "--pubkey", FIX / "fixture_boot.pub")
    assert r.returncode == 0 and r.stdout.startswith("OK: v2"), r.stderr + r.stdout


@needs_mldsa
def test_verify_blob_accepts_v3_fixture():
    r = run(TOOL, "--verify-blob", FIX / "kernel_signed_v3.bin", "--pubkey", FIX / "fixture_boot.pub",
            "--mldsa-pubkey", FIX / "fixture_boot_mldsa65.pub")
    assert r.returncode == 0 and r.stdout.startswith("OK: v3"), r.stderr + r.stdout
    assert "pq_key_id=0xF706" in r.stdout


def test_verify_blob_v3_needs_mldsa_pubkey():
    r = run(TOOL, "--verify-blob", FIX / "kernel_signed_v3.bin", "--pubkey", FIX / "fixture_boot.pub")
    assert r.returncode != 0 and "mldsa-pubkey" in (r.stderr + r.stdout)


@needs_mldsa
def test_verify_blob_v3_rejects_tamper(tmp_path):
    # ML-DSA half tampered, Ed25519 half intact.
    b = bytearray((FIX / "kernel_signed_v3.bin").read_bytes())
    b[128 + 50] ^= 1
    (tmp_path / "t.bin").write_bytes(b)
    r = run(TOOL, "--verify-blob", tmp_path / "t.bin", "--pubkey", FIX / "fixture_boot.pub",
            "--mldsa-pubkey", FIX / "fixture_boot_mldsa65.pub")
    assert r.returncode != 0 and "ML-DSA-65 signature INVALID" in (r.stderr + r.stdout)
    # Ed25519 half tampered.
    b = bytearray((FIX / "kernel_signed_v3.bin").read_bytes())
    b[52 + 5] ^= 1
    (tmp_path / "e.bin").write_bytes(b)
    r = run(TOOL, "--verify-blob", tmp_path / "e.bin", "--pubkey", FIX / "fixture_boot.pub",
            "--mldsa-pubkey", FIX / "fixture_boot_mldsa65.pub")
    assert r.returncode != 0 and "Ed25519 signature INVALID" in (r.stderr + r.stdout)
    # v3 Ed25519 half re-wrapped into the v2 header: domain separation.
    v2 = bytearray((FIX / "kernel_signed.bin").read_bytes())
    v2[52:116] = (FIX / "kernel_signed_v3.bin").read_bytes()[52:116]
    (tmp_path / "w.bin").write_bytes(v2)
    r = run(TOOL, "--verify-blob", tmp_path / "w.bin", "--pubkey", FIX / "fixture_boot.pub")
    assert r.returncode != 0 and "Ed25519 signature INVALID" in (r.stderr + r.stdout)


def test_v3_header_layout():
    b = (FIX / "kernel_signed_v3.bin").read_bytes()
    assert len(b) == 4096 + len(PAYLOAD)
    assert b[:4] == b"NXKL" and b[8] == 3 and b[9] == 3 and b[120] == 3
    assert struct.unpack_from("<I", b, 4)[0] == len(PAYLOAD)
    assert struct.unpack_from("<II", b, 12) == (0xD604, 5)
    assert struct.unpack_from("<I", b, 116)[0] == 0xF706
    assert b[10:12] == b"\0\0" and b[121:128] == b"\0" * 7
    assert b[3437:4096] == b"\0" * (4096 - 3437)
    assert hashlib.sha256(PAYLOAD).digest() == b[20:52]
    assert b[4096:] == PAYLOAD


def test_sdimage_places_v3_image_at_plus_eight_sectors(tmp_path):
    skel = tmp_path / "skel.bin"
    skel.write_bytes(b"\x7fSKEL" + b"\0" * 1020)
    out = tmp_path / "out.img"
    r = run(PACK, "--signed", skel, FIX / "kernel_signed_v3.bin", out)
    assert r.returncode == 0, r.stderr
    img = out.read_bytes()
    assert img[KERNEL_OFF:KERNEL_OFF + 4] == b"NXKL" and img[KERNEL_OFF + 8] == 3
    assert img[KERNEL_OFF:KERNEL_OFF + 4096] == (FIX / "kernel_signed_v3.bin").read_bytes()[:4096]
    assert img[KERNEL_OFF + 4096:KERNEL_OFF + 4096 + len(PAYLOAD)] == PAYLOAD
    assert "@LBA 16384/16392" in r.stdout
    # v2 blob still lands at +1 sector.
    r = run(PACK, "--signed", skel, FIX / "kernel_signed.bin", out)
    assert r.returncode == 0, r.stderr
    img = out.read_bytes()
    assert img[KERNEL_OFF + 8] == 2
    assert img[KERNEL_OFF + 512:KERNEL_OFF + 512 + len(PAYLOAD)] == PAYLOAD
    assert "@LBA 16384/16385" in r.stdout


def test_sdimage_rejects_unknown_signed_header_version(tmp_path):
    skel = tmp_path / "skel.bin"
    skel.write_bytes(b"\0" * 1024)
    bad = bytearray((FIX / "kernel_signed.bin").read_bytes())
    bad[8] = 4
    (tmp_path / "bad.bin").write_bytes(bad)
    r = run(PACK, "--signed", skel, tmp_path / "bad.bin", tmp_path / "o.img")
    assert r.returncode != 0 and "header_version" in r.stderr
    # A v3 blob truncated to its header alone is refused too.
    (tmp_path / "short.bin").write_bytes((FIX / "kernel_signed_v3.bin").read_bytes()[:4096])
    r = run(PACK, "--signed", skel, tmp_path / "short.bin", tmp_path / "o.img")
    assert r.returncode != 0 and "header(4096)" in r.stderr


@needs_mldsa
def test_sign_then_verify_round_trip_v2_and_v3(tmp_path):
    """Fresh keys (not the fixtures): sign an arbitrary image both ways and
    verify with the tool; proves the emitter and the checker agree beyond
    the committed fixture bytes."""
    from cryptography.hazmat.primitives import serialization
    from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey

    k = Ed25519PrivateKey.generate()
    pem = tmp_path / "k.pem"
    pem.write_bytes(k.private_bytes(serialization.Encoding.PEM, serialization.PrivateFormat.PKCS8,
                                    serialization.NoEncryption()))
    pub = tmp_path / "k.pub"
    pub.write_bytes(k.public_key().public_bytes(serialization.Encoding.Raw, serialization.PublicFormat.Raw))
    img = tmp_path / "img.bin"
    img.write_bytes(bytes(range(256)) * 10)
    r = run(TOOL, "--key", pem, "--allow-classical", "--image", img, "--kind", "bl31", "--image-version", "9", "--out", tmp_path / "v2.bin")
    assert r.returncode == 0, r.stderr
    r = run(TOOL, "--verify-blob", tmp_path / "v2.bin", "--pubkey", pub)
    assert r.returncode == 0 and r.stdout.startswith("OK: v2 b'BL31'"), r.stderr + r.stdout
    r = run(REPO / "tools" / "sign_ota_manifest.py", "sign", "--key", pem, "--allow-classical",
            "--image", img, "--version", "9", "--out", tmp_path / "mf1.nxota")
    assert r.returncode == 0, r.stderr
    assert (tmp_path / "mf1.nxota").read_bytes()[:8] == b"NXOTAMF1"
    r = run(REPO / "tools" / "sign_ota_manifest.py", "keygen", "--algorithm", "ml-dsa-65", "--out", tmp_path / "pq.pem")
    assert r.returncode == 0, r.stderr
    r = run(TOOL, "--key", pem, "--mldsa-key", tmp_path / "pq.pem", "--pq-key-id", "0xF777", "--image", img,
            "--kind", "bl31", "--image-version", "9", "--out", tmp_path / "v3.bin")
    assert r.returncode == 0, r.stderr
    r = run(TOOL, "--verify-blob", tmp_path / "v3.bin", "--pubkey", pub, "--mldsa-pubkey", tmp_path / "pq.pub")
    assert r.returncode == 0 and "OK: v3 b'BL31'" in r.stdout and "pq_key_id=0xF777" in r.stdout, r.stderr + r.stdout
