#!/usr/bin/env python3
"""Provision local ML-DSA-65 SSH test keys without storing secrets in the repo."""

import argparse
import os
from pathlib import Path
import subprocess


def generate_private(path: Path) -> None:
    if path.exists():
        return
    tmp = path.with_suffix(path.suffix + ".tmp")
    try:
        subprocess.run(
            ["openssl", "genpkey", "-algorithm", "ML-DSA-65", "-out", str(tmp)],
            check=True,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.PIPE,
        )
        os.chmod(tmp, 0o600)
        tmp.replace(path)
    finally:
        tmp.unlink(missing_ok=True)


def write_public(private: Path, public: Path) -> None:
    if public.exists():
        return
    der = subprocess.run(
        ["openssl", "pkey", "-in", str(private), "-pubout", "-outform", "DER"],
        check=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    ).stdout
    if len(der) < 1952:
        raise RuntimeError("OpenSSL returned a truncated ML-DSA-65 public key")
    tmp = public.with_suffix(public.suffix + ".tmp")
    tmp.write_bytes(der[-1952:])
    tmp.replace(public)


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--out-dir", type=Path, required=True)
    args = parser.parse_args()
    args.out_dir.mkdir(parents=True, exist_ok=True)
    host = args.out_dir / "sshd_host_mldsa65.pem"
    admin = args.out_dir / "sshd_admin_mldsa65.pem"
    public = args.out_dir / "sshd_admin_mldsa65.pub"
    generate_private(host)
    generate_private(admin)
    write_public(admin, public)
    print(f"host={host} admin-public={public}")


if __name__ == "__main__":
    main()
