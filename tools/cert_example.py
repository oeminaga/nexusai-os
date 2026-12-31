#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only
"""Example trust-bundle provisioning for a LAB image (`make cert-example`).

An image `make flash` builds says `cert: not provisioned` because nothing
sets the four build inputs of the trust bundle (root public keys, tenant,
group).  This makes a complete example set under `.state/cert-example/`:

  root.*       bundle root key pair (hybrid Ed25519 + ML-DSA-65)
  signer.*     signer key pair + `signer.bin`, valid one year
  ca / workstation-1 / recovery-1   example X.509 certificates (OpenSSL)
  example.nxcb the signed bundle to `cert load` on the device
  kernel.env   the four NEXUSAI_CERT_* settings

The keys are made once and KEPT (a flashed image trusts this root); every
later run only signs a new bundle with the next sequence number.

LAB ONLY: the root private key lies on this machine.  A real root stays
offline and the bundles come from the certificate service.
"""

from __future__ import annotations

import argparse
import json
import shutil
import subprocess
import sys
import time
from pathlib import Path

YEAR = 365 * 86400


def run(command: list[str]) -> None:
    result = subprocess.run(command, capture_output=True, text=True, check=False)
    if result.returncode != 0:
        sys.exit(f"cert-example: {' '.join(command[:3])} ... failed:\n{result.stderr.strip()}")


def openssl() -> str:
    for candidate in ("/opt/homebrew/opt/openssl@3/bin/openssl", shutil.which("openssl")):
        if candidate and Path(candidate).exists():
            return candidate
    sys.exit("cert-example: openssl not found (needed for the example certificates)")


def certify(tool: str, out: Path, name: str, bits: int, serial: int, usage: str) -> None:
    """Self-signed example certificate `<name>.der`; its key stays beside it."""
    pem = out / f"{name}.pem"
    run(
        [
            tool, "req", "-x509", "-noenc", "-sha256",
            "-newkey", f"rsa:{bits}",
            "-keyout", str(out / f"{name}-key.pem"),
            "-out", str(pem),
            "-subj", f"/O=NexusAI example/CN={name}",
            "-set_serial", str(serial),
            "-days", "3650",
            "-addext", f"keyUsage=critical,{usage}",
        ]
    )
    run([tool, "x509", "-in", str(pem), "-outform", "DER", "-out", str(out / f"{name}.der")])


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--dir", required=True, type=Path)
    parser.add_argument("--tenant", required=True)
    parser.add_argument("--group", required=True)
    parser.add_argument("--mkbundle", required=True, help="command line that runs mkbundle")
    args = parser.parse_args()

    for label, value in (("tenant", args.tenant), ("group", args.group)):
        if len(value) != 32 or any(c not in "0123456789abcdefABCDEF" for c in value):
            sys.exit(f"cert-example: {label} must be exactly 32 hex characters")

    out = args.dir.resolve()
    # Private keys live here: owner-only, also for a folder of an earlier run.
    out.mkdir(mode=0o700, parents=True, exist_ok=True)
    out.chmod(0o700)
    mkbundle = args.mkbundle.split()
    now = int(time.time())

    if not (out / "root.ed25519.pub").exists():
        run(mkbundle + ["keygen", str(out / "root")])
        run(mkbundle + ["keygen", str(out / "signer")])
        (out / "signer.bin").unlink(missing_ok=True)
    signer_until = out / "signer.until"
    if not (out / "signer.bin").exists() or int(signer_until.read_text()) < now + 30 * 86400:
        run(
            mkbundle
            + [
                "signer", "--root", str(out / "root"), "--key", str(out / "signer"),
                "--key-id", "1",
                "--not-before", str(now - 86400), "--not-after", str(now + YEAR),
                "-o", str(out / "signer.bin"),
            ]
        )
        signer_until.write_text(str(now + YEAR))
    if not (out / "recovery-1.der").exists():
        tool = openssl()
        certify(tool, out, "ca", 2048, 1, "keyCertSign,cRLSign")
        certify(tool, out, "workstation-1", 2048, 2, "keyEncipherment")
        certify(tool, out, "recovery-1", 4096, 3, "keyEncipherment")

    seq_file = out / "seq"
    seq = int(seq_file.read_text()) + 1 if seq_file.exists() else 1
    spec = {
        "tenant": args.tenant.lower(),
        "group": args.group.lower(),
        "seq": seq,
        # One hour back: a device clock slightly behind this machine's still
        # accepts the bundle (the device refuses one issued in its future).
        "issued_at": now - 3600,
        "not_after": now + YEAR - 86400,
        "ca": ["ca.der"],
        "recipients": [
            {"kind": "workstation", "name": "workstation-1", "cert": "workstation-1.der"},
            {"kind": "recovery", "name": "recovery-1", "cert": "recovery-1.der"},
        ],
        "revoked": [],
        "identities": [],
    }
    (out / "example.json").write_text(json.dumps(spec, indent=2) + "\n")
    # A v1 body on purpose: a v2 bundle makes the bundle the only grantor of
    # mTLS clients (zero-trust policy), which an example must not switch on.
    run(
        mkbundle
        + [
            "bundle", "--signer", str(out / "signer.bin"), "--key", str(out / "signer"),
            "--spec", str(out / "example.json"), "-o", str(out / "example.nxcb"), "--v1",
        ]
    )
    seq_file.write_text(str(seq))

    env = {
        "NEXUSAI_CERT_ROOT_ED25519_PUBKEY_PATH": str(out / "root.ed25519.pub"),
        "NEXUSAI_CERT_ROOT_MLDSA65_PUBKEY_PATH": str(out / "root.mldsa65.pub"),
        "NEXUSAI_CERT_TENANT": spec["tenant"],
        "NEXUSAI_CERT_GROUP": spec["group"],
    }
    (out / "kernel.env").write_text("".join(f"{k}={v}\n" for k, v in env.items()))

    print(f"cert-example: bundle seq {seq} -> {out / 'example.nxcb'}")
    print("cert-example: LAB ONLY - the root private key is on this machine.")
    print("  1. build the image with the example root:   make flash   (default there)")
    print("     (other builds: CERT_EXAMPLE=1, or the settings in kernel.env)")
    print("  2. copy the bundle to the device, e.g.:     sftp> put example.nxcb /var/example.nxcb")
    print("  3. at the device's local console:           cert load /var/example.nxcb")
    print("                                              cert status")


if __name__ == "__main__":
    main()
