# Boot-image fixtures (verified-boot skeleton, RFC 0002 Phase 2 / PQC-4b)

Consumed by `tests/kernel_unit_tests.rs` (`skeleton_verify_tests`, mounting
the real `boot/rk3588-skeleton/src/verify.rs`) and by
`tests/python/test_sign_boot_image.py`.

**PUBLIC BY CONSTRUCTION — fixtures only.** Every private key here is
derived from a fixed, published seed so the fixtures are reproducible;
none of these keys may ever be a trust anchor on a device. Private halves
are not committed.

| file | what | seed |
|---|---|---|
| `fixture_boot.pub` | raw 32-byte Ed25519 public key (`key_id` 0xD604) | `03` × 32 (Ed25519 private bytes) |
| `fixture_boot_mldsa65.pub` | raw 1952-byte ML-DSA-65 public key (`pq_key_id` 0xF706) | `06` × 32 (`openssl genpkey -pkeyopt hexseed:`) |
| `kernel_payload.bin` | 96-byte stand-in image | — |
| `kernel_signed.bin` | v2 header (512 B, Ed25519) + payload, image_version 5 | — |
| `kernel_signed_v3.bin` | v3 header (4096 B, Ed25519 + ML-DSA-65) + payload, image_version 5 | — |

Regenerate (needs `cryptography` and OpenSSL ≥ 3.5 on PATH):

```bash
T=$(mktemp -d)
python3 - "$T" <<'PY'
import sys, pathlib
from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
k = Ed25519PrivateKey.from_private_bytes(bytes([0x03]*32))
pathlib.Path(sys.argv[1], "boot.pem").write_bytes(k.private_bytes(
    serialization.Encoding.PEM, serialization.PrivateFormat.PKCS8, serialization.NoEncryption()))
PY
python3 tools/sign_ota_manifest.py keygen --algorithm ml-dsa-65 --seed $(python3 -c "print('06'*32)") --out $T/boot_mldsa65.pem
cp $T/boot_mldsa65.pub tests/fixtures/bootimage/fixture_boot_mldsa65.pub
python3 tools/sign_boot_image.py --key $T/boot.pem --allow-classical \
    --image tests/fixtures/bootimage/kernel_payload.bin \
    --kind kernel --image-version 5 --out tests/fixtures/bootimage/kernel_signed.bin
python3 tools/sign_boot_image.py --key $T/boot.pem --mldsa-key $T/boot_mldsa65.pem \
    --image tests/fixtures/bootimage/kernel_payload.bin --kind kernel --image-version 5 \
    --out tests/fixtures/bootimage/kernel_signed_v3.bin
rm -rf $T
```

ML-DSA-65 signatures are randomised, so `kernel_signed_v3.bin` differs
byte-for-byte on each regeneration while staying valid; the host tests
verify it rather than comparing bytes.
