# Post-quantum signature fixtures (PQC-4a, 2026-10-11)

Cross-implementation known-answer vector for `src/kernel/pqc_sig.rs`
(`pqc_sig_tests` in `tests/kernel_unit_tests.rs`): OpenSSL 3.6.2 produced the
ML-DSA-65 (FIPS 204, pure mode, empty context) signature; the RustCrypto
`ml-dsa` crate verifies it on the host, so a regression in either the crate
pin or our wrapper shows up against an independent implementation.

The key is the seeded ML-DSA-65 dev key `0505…05` (32 bytes of `0x05`) —
**PUBLIC BY CONSTRUCTION**, fixtures only, never for a real image.  It is
the same dev key as `tests/fixtures/ota/fixture_mldsa65.pub`.  The private
PEM is NOT committed; regenerate it locally (OpenSSL ≥ 3.5):

```bash
openssl genpkey -algorithm ML-DSA-65 \
    -pkeyopt hexseed:0505050505050505050505050505050505050505050505050505050505050505 \
    -out /tmp/mldsa65_dev.pem
openssl pkey -in /tmp/mldsa65_dev.pem -pubout -outform DER -out /tmp/mldsa65_dev.der
python3 -c "d=open('/tmp/mldsa65_dev.der','rb').read(); open('tests/fixtures/pqc/mldsa65_kat.pub','wb').write(d[-1952:]); open('tests/fixtures/pqc/mldsa65_kat.msg','wb').write(bytes(range(32)))"
openssl pkeyutl -sign -inkey /tmp/mldsa65_dev.pem -rawin \
    -in tests/fixtures/pqc/mldsa65_kat.msg -out tests/fixtures/pqc/mldsa65_kat.sig
```

`mldsa65_kat.pub` is the raw 1952-byte key (the SPKI DER minus OpenSSL's
22-byte `id-ml-dsa-65` prefix); `mldsa65_kat.sig` is 3309 bytes.  ML-DSA
signing is hedged (randomised), so re-signing yields a different but equally
valid `.sig`.
