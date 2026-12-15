# Factory provisioning (per-device identity)

Status: procedure written 2026-12-12; not yet exercised on a production
line.  Release gate: `docs/PRODUCTION_READINESS.md` blocker 2.  Controls:
SOC 2 CC6.1, ISO 27001 A.8.24, IEC 81001-5-1 5.4, HIPAA 164.312(a)(2)(iv).

Every shipped device gets its own TLS identity, SSH host key and
encrypted-filesystem seed.  `branding.yaml` stays the development
configuration; a device build takes its identity from `NEXUSAI_*`
environment variables, which `build.rs` reads first.

## Steps for one device

1. Generate the identity on the factory host (never on a developer laptop):

   ```bash
   # In-house manufacturing CA:
   python3 tools/provision_device.py --out-root /secure/factory/devices \
       ca-signed --serial DEV-0001 --hostname dev0001.example.com \
       --ca-cert /secure/ca/ca.crt --ca-key /secure/ca/ca.key
   # or an external CA: `csr`, submit the CSR, then `merge-cert`.
   ```

   The `self-signed` flow is for benches only; the release gate refuses a
   self-signed device certificate.

2. Write the device env file from
   [`deploy/production/device.env.example`](../../deploy/production/device.env.example)
   to `/secure/factory/DEV-0001.env`, outside the repository.

3. Build with that environment and run the gate against it:

   ```bash
   set -a; . /secure/factory/DEV-0001.env; set +a
   make image-orangepi-5b-full
   bash scripts/production-readiness-checks.sh --device-env=/secure/factory/DEV-0001.env
   ```

4. Archive `/secure/factory/devices/DEV-0001/manifest.json` with the
   device record.  Revoke with `python3 tools/provision_device.py revoke`.

## What is still open

- **The filesystem seed is compiled into the image on the same card as the
  data** (`PRODUCTION_READINESS.md` blocker 8).  A provisioned build gives a
  stable key, but anyone holding the card can extract the seed.  Production
  needs the seed in hardware (secure element, OTP/eFuse or TPM); until then
  this procedure does not close blocker 8.
- The private TLS and SSH keys are also compiled into the image, so the
  built image is as sensitive as the keys: keep it on the factory host and
  delete it after flashing.
- One image per device: the image carries that device's identity and must
  never be flashed onto another device.
