# Driver publisher review and certification

NexusAI driver certification is a **technical publisher-review record**, not a
regulatory, safety, medical-device, or production certification. NexusAI OS is
pre-production. Native EL1 modules remain fully privileged code even when their
signatures and review records verify.

## Trust layers

1. The `NXDRV001` trailer binds the driver name, execution model, bus, address,
   and lifecycle flags to the ELF bytes.
2. The NSMF Ed25519 manifest signs the complete ELF+trailer package, grants
   `hw-bus`, and carries the script id and monotonically increasing version.
   The device enforces this layer at installation and again at restoration.
3. A driver review certificate is a separate Ed25519 signature over canonical
   JSON. Its payload binds the package SHA-256, manifest SHA-256, descriptor,
   reviewer, review date, target platforms, and evidence locations. It provides
   publication provenance; it never grants a device capability.

A catalog entry without a valid review certificate is a sample. Samples may be
useful for development, but the site must not present them as publisher
reviewed. An unsigned sample package must be signed by the operator whose public
key is provisioned on the destination device.

## Review requirements

Before issuing a review certificate, the publisher must:

- identify the exact source commit and perform a security review of the driver;
- have a second reviewer examine native EL1 code and every MMIO/IRQ access;
- run `make test-nxdrv` and the applicable end-to-end tests;
- record target platforms separately: QEMU evidence is not board evidence;
- check the bus/address scope, lifecycle flags, ABI version, and rollback
  version against the submitted package;
- record reproducible evidence paths or URLs in the review payload;
- keep the publisher private key offline and never commit it to the repository.

The reviewer and date are assertions made by the publisher key holder. The
signature proves which key signed those assertions and which bytes were
reviewed; it does not independently prove that the review was thorough. Pin the
publisher public key independently of the download link. Removing a catalog
entry withdraws the publication, but does not revoke a package already trusted
or installed by a device operator.

## Issue and verify a certificate

First sign the package with the same publisher key whose raw 32-byte public key
is available for verification:

```bash
python3 tools/nxdrv.py sign \
  --priv publisher-ed25519.pem --package build/native-irq.nxdrv \
  --script-id 45 --version 1 --out build/native-irq.nsmf

python3 tools/nxdrv.py certify \
  --priv publisher-ed25519.pem --pub publisher.pub.raw \
  --package build/native-irq.nxdrv --manifest build/native-irq.nsmf \
  --reviewer "Driver review board" --review-date 2026-12-03 \
  --target qemu-virt --evidence docs/evidence/drivers/native-irq-qemu.txt \
  --out review.json
```

Verify both the package and the signed review record offline:

```bash
python3 tools/nxdrv.py verify-cert \
  --pub publisher.pub.raw --certificate review.json \
  --package build/native-irq.nxdrv --manifest build/native-irq.nsmf
```

`certify` refuses a bad package signature, mismatched descriptor, invalid
review date, empty evidence, or unsupported execution scope. `verify-cert`
refuses any package, manifest, payload, or signature change.

## Publish the library

`drivers/catalog.json` is the source of truth for the public library. Samples
carry build instructions; reviewed entries additionally name their manifest,
review certificate, and publisher public key. Generate the static page and
public catalog, then check that the generated files are current:

```bash
python3 tools/driver_catalog.py build
python3 tools/driver_catalog.py check
make test-driver-library
```

The generated files under `docs/site/drivers/` are publication artifacts. Do
not put private keys, device secrets, or unreviewed binary manifests there.
