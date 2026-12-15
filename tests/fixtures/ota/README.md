# OTA-2 fixtures (`ota2_*`)

Negative-path host suite for the REAL `src/kernel/ota.rs` state machine
(`ota_real_tests` in `tests/kernel_unit_tests.rs`). These are separate from
the pre-existing `artifact_ed25519.nxota` / `artifact_ecdsa_p256.nxota` pair
(RFC 0002 Phase 1, `ota_artifact_tests`), which exercise the wire-format
parser only.

## Regenerating

Deterministic dev keypair, seed `0404...04` (32 bytes of `0x04`) —
**PUBLIC BY CONSTRUCTION**, fixtures only, never use for a real image. The
private half (`ota2_dev_key.pem`) is NOT committed; regenerate it locally
before re-signing.

```bash
python3 tools/sign_ota_manifest.py keygen \
    --out /tmp/ota2_dev_key.pem --algorithm ed25519 \
    --seed 0404040404040404040404040404040404040404040404040404040404040404 \
    --force
# wrote /tmp/ota2_dev_key.pem and /tmp/ota2_dev_key.pub — the .pub bytes
# must match the committed tests/fixtures/ota/ota2_fixture.pub exactly.

for v in 5 7 8; do
  python3 tools/sign_ota_manifest.py sign \
      --key /tmp/ota2_dev_key.pem --allow-classical \
      --image tests/fixtures/ota/ota2_image.bin \
      --version "$v" --target host-test --notes "OTA-2 fixture v$v" \
      --out "tests/fixtures/ota/ota2_v${v}_ed25519.nxota"
done

cp /tmp/ota2_dev_key.pub tests/fixtures/ota/ota2_fixture.pub
```

`ota2_image.bin` (4096 bytes, `bytes(range(256)) * 16`) and
`ota2_image_other.bin` (the same bytes plus a trailing `TAMPERED` suffix,
used only to simulate a post-verify image swap — it is never signed) were
generated with:

```bash
python3 -c "
with open('tests/fixtures/ota/ota2_image.bin', 'wb') as f:
    f.write(bytes(range(256)) * 16)
with open('tests/fixtures/ota/ota2_image_other.bin', 'wb') as f:
    f.write(bytes(range(256)) * 16 + b'TAMPERED')
"
```

All three `.nxota` artifacts are signed over `ota2_image.bin`; all name
`key_id = 0xD604` (the default Ed25519 OTA-verify slot — matches
`security::SLOT_OTA_VERIFY_ED25519`) at `manifest_version` 5, 7, and 8
respectively. The test suite registers `ota2_fixture.pub` under
`KeyRole::OtaVerify` / `SLOT_OTA_VERIFY_ED25519` via
`security::provision_trusted_key` before each scenario (then resets the
registry with the `#[cfg(test)]`-only `security::__test_reset_registry`
added for this task).

## Hybrid fixtures (PQC-4a, 2026-10-11) — `NXOTAMF2`

`artifact_hybrid.nxota` (v7 over `fixture_image.bin`, target `orangepi-5b`,
QEMU `test-ota-delivery`) and `ota2_v7_hybrid.nxota` (v7 over
`ota2_image.bin`, `ota_real_tests`) carry an Ed25519 signature AND an
ML-DSA-65 (FIPS 204) signature over the same manifest hash; the device must
verify both.  Ed25519 halves use the existing seeded dev keys (`0101…01` for
the QEMU set, `0404…04` for `ota2`); the ML-DSA-65 half uses the seeded dev
key `0505…05` whose raw 1952-byte public key is `fixture_mldsa65.pub` (the
same key as `tests/fixtures/pqc/mldsa65_kat.pub`).  All three seeds are
PUBLIC BY CONSTRUCTION — fixtures only.  Private halves are not committed.
ML-DSA signing is hedged, so re-signing changes the bytes but not validity.
Needs OpenSSL >= 3.5 on PATH (the tool shells out for ML-DSA).

```bash
python3 tools/sign_ota_manifest.py keygen --out /tmp/fixture_ed.pem --force \
    --seed 0101010101010101010101010101010101010101010101010101010101010101
python3 tools/sign_ota_manifest.py keygen --out /tmp/ota2_dev_key.pem --force \
    --seed 0404040404040404040404040404040404040404040404040404040404040404
python3 tools/sign_ota_manifest.py keygen --out /tmp/mldsa65_dev.pem --force \
    --algorithm ml-dsa-65 \
    --seed 0505050505050505050505050505050505050505050505050505050505050505
cp /tmp/mldsa65_dev.pub tests/fixtures/ota/fixture_mldsa65.pub

python3 tools/sign_ota_manifest.py sign --key /tmp/fixture_ed.pem \
    --mldsa-key /tmp/mldsa65_dev.pem --image tests/fixtures/ota/fixture_image.bin \
    --version 7 --target orangepi-5b --notes "host-test fixture" \
    --out tests/fixtures/ota/artifact_hybrid.nxota
python3 tools/sign_ota_manifest.py sign --key /tmp/ota2_dev_key.pem \
    --mldsa-key /tmp/mldsa65_dev.pem --image tests/fixtures/ota/ota2_image.bin \
    --version 7 --target host-test --notes "OTA-2 hybrid fixture v7" \
    --out tests/fixtures/ota/ota2_v7_hybrid.nxota

python3 tools/sign_ota_manifest.py verify --artifact tests/fixtures/ota/artifact_hybrid.nxota \
    --pubkey tests/fixtures/ota/fixture_ed.pub --mldsa-pubkey tests/fixtures/ota/fixture_mldsa65.pub \
    --image tests/fixtures/ota/fixture_image.bin
```

`make test-ota-delivery` builds with `NEXUSAI_OTA_TRUSTED_MLDSA65_PUBKEY_PATH=tests/fixtures/ota/fixture_mldsa65.pub`
and `NEXUSAI_OTA_TRUSTED_PUBKEY=<hex of fixture_ed.pub>`; `test-net-routing`
keeps fetching the MF1 `artifact_ed25519.nxota` (the N-1 rule's evidence).

## OTA-8b QEMU multi-boot fixtures (`ota_ab_*`)

`tools/qemu_harness/scenarios/ota_ab.py` (`make test-ota-ab`) needs
multiple manifest versions over a REAL on-disk write+readback path in
QEMU, through `ota fetch`/`ota install`'s full pipeline — unlike the
`ota2_*` fixtures above, which only ever reach `ota::verify_artifact` /
`ota_artifact::parse_artifact` directly on in-memory buffers from
`tests/kernel_unit_tests.rs`'s `ota_real_tests`.

Driving a real multi-KB image through that on-disk path for the first
time surfaced a genuine kernel bug: `src/kernel/cpufeatures.rs`'s
`sha256()` (both its `sha256_hw` and `sha256_sw` paths, and separately
`hmac_sha256`) silently truncates any input over ~1900 bytes before
hashing, so `ota_doorbell::verify_readback` fails "post-write readback
digest mismatch" for any image that size or larger. See
`docs/PRODUCTION_READINESS.md`'s dated entry and
`.superpowers/sdd/2026-09-29-gap-ota-real-media/task-8b-report.md` for
the full writeup — not fixed here, out of OTA-8b's scope. To keep
exercising the real OTA state machine instead of this unrelated bug,
these fixtures use a 512-byte image (comfortably under the cliff) rather
than reusing `ota2_image.bin` (4096 bytes, which trips it on every
fetch).

Same deterministic dev keypair as the `ota2_*` fixtures above (seed
`0404...04`, `key_id=0xD604`, Ed25519, public key committed as
`ota2_fixture.pub` — no new trust anchor was introduced):

```bash
python3 tools/sign_ota_manifest.py keygen \
    --out /tmp/ota2_dev_key.pem --algorithm ed25519 \
    --seed 0404040404040404040404040404040404040404040404040404040404040404 \
    --force
# the .pub bytes must match the committed tests/fixtures/ota/ota2_fixture.pub

python3 -c "
with open('tests/fixtures/ota/ota_ab_image.bin', 'wb') as f:
    f.write(bytes(range(256)) * 2)
"
for v in 5 7 8; do
  python3 tools/sign_ota_manifest.py sign \
      --key /tmp/ota2_dev_key.pem --allow-classical \
      --image tests/fixtures/ota/ota_ab_image.bin \
      --version "$v" --target host-test \
      --notes "OTA-8b QEMU multi-boot fixture v$v (small image: cpufeatures::sha256_hw truncates >1900B inputs to a wrong digest, see task-8b-report.md)" \
      --out "tests/fixtures/ota/ota_ab_v${v}_ed25519.nxota"
done
```

(The `--notes` text above is the exact string embedded in the three
committed `.nxota` files' payloads, verified byte-for-byte — it predates
the later correction that the truncation is unconditional across BOTH
`sha256_hw` and `sha256_sw`, not hardware-path-specific; see
`tools/qemu_harness/scenarios/ota_ab.py`'s module docstring and
`docs/PRODUCTION_READINESS.md` for the corrected, current wording. The
fixtures were not re-signed to match purely to avoid churn over a
cosmetic notes-field string that carries no behavioral weight.)

`target='host-test'`, matching the `ota2_*` convention above — NOT the
`qemu-virt` target string a future OTA-9 target-check task's plan uses.
If OTA-9 lands a target check that rejects `host-test`, these fixtures
(and the `ota2_*` ones) will need re-signing with the new target string;
flagged for that task, not addressed here.

`make test-ota-ab` provisions the trust anchor the same way
`make test-ota-delivery` provisions `fixture_ed.pub`:
`NEXUSAI_OTA_TRUSTED_PUBKEY=<hex of ota2_fixture.pub>` (no
`NEXUSAI_OTA_TRUSTED_MLDSA65_PUBKEY_PATH` — these are classical-only
`NXOTAMF1` artifacts, same algorithm as `ota2_*`). Both this recipe and
`test-net-routing` explicitly build with `NEXUSAI_OTA_ALLOW_CLASSICAL=1` for
N-1 migration coverage; normal builds refuse these artifacts.
