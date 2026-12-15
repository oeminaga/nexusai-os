#!/usr/bin/env python3
"""Generate disposable CMS certificates and assert OpenSSL 3 decryption."""

import argparse
import datetime
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parent.parent
RECIPIENTS = ("rsa2048", "p256", "rsa4096")


def openssl3() -> tuple[str, str]:
    candidates = []
    configured = os.environ.get("CMS_CHECK_OPENSSL")
    if configured:
        candidates.append(configured)
    candidates.extend(
        [
            "/opt/homebrew/opt/openssl@3/bin/openssl",
            shutil.which("openssl") or "openssl",
        ]
    )
    errors = []
    for candidate in dict.fromkeys(candidates):
        try:
            result = subprocess.run(
                [candidate, "version"],
                check=False,
                capture_output=True,
                text=True,
            )
        except OSError as error:
            errors.append(f"{candidate}: {error}")
            continue
        version = result.stdout.strip()
        if result.returncode == 0 and version.startswith("OpenSSL 3."):
            return candidate, version
        errors.append(f"{candidate}: {version or result.stderr.strip()}")
    raise RuntimeError(
        "OpenSSL 3 is required (macOS LibreSSL is not supported): " + "; ".join(errors)
    )


def run(command: list[str], *, env: dict[str, str] | None = None) -> subprocess.CompletedProcess:
    result = subprocess.run(
        command,
        check=False,
        capture_output=True,
        text=True,
        env=env,
    )
    if result.returncode != 0:
        rendered = " ".join(command)
        raise RuntimeError(
            f"command failed ({result.returncode}): {rendered}\n"
            f"stdout:\n{result.stdout}\nstderr:\n{result.stderr}"
        )
    return result


def metadata(openssl: str, cert: Path, env: dict[str, str]) -> dict[str, str | int]:
    output = run(
        [
            openssl,
            "x509",
            "-in",
            str(cert),
            "-noout",
            "-serial",
            "-startdate",
            "-enddate",
            "-fingerprint",
            "-sha256",
        ],
        env=env,
    ).stdout
    values: dict[str, str | int] = {}
    for line in output.splitlines():
        if line.startswith("serial="):
            values["serial"] = line.split("=", 1)[1].lower()
        elif line.startswith("notBefore="):
            values["not_before"] = parse_openssl_time(line.split("=", 1)[1])
        elif line.startswith("notAfter="):
            values["not_after"] = parse_openssl_time(line.split("=", 1)[1])
        elif "Fingerprint=" in line:
            values["fingerprint"] = line.split("=", 1)[1].replace(":", "").lower()
    expected = {"serial", "not_before", "not_after", "fingerprint"}
    if set(values) != expected:
        raise RuntimeError(f"could not parse OpenSSL metadata for {cert}: {output}")
    return values


def parse_openssl_time(value: str) -> int:
    parsed = datetime.datetime.strptime(value, "%b %d %H:%M:%S %Y %Z")
    return int(parsed.replace(tzinfo=datetime.timezone.utc).timestamp())


def generate_fixtures(directory: Path, openssl: str, version: str) -> None:
    directory.mkdir(parents=True, exist_ok=True)
    if any(directory.iterdir()):
        raise RuntimeError(f"fixture directory is not empty: {directory}")
    env = os.environ.copy()
    env["LC_ALL"] = "C"
    records: dict[str, dict[str, str | int]] = {}

    def certify(
        name: str,
        *,
        subject: str,
        serial: str,
        newkey: str | None = None,
        key: Path | None = None,
        curve: str | None = None,
        usage: str | None = "keyEncipherment",
        not_before: str = "240101000000Z",
        not_after: str = "491231235959Z",
    ) -> None:
        key_path = directory / f"{name}-key.pem"
        cert_path = directory / f"{name}.pem"
        command = [
            openssl,
            "req",
            "-x509",
            "-noenc",
            "-keyout",
            str(key_path),
            "-out",
            str(cert_path),
            "-subj",
            subject,
            "-set_serial",
            serial,
            "-not_before",
            not_before,
            "-not_after",
            not_after,
            "-sha256",
        ]
        if newkey is not None:
            command.extend(["-newkey", newkey])
        else:
            if key is None:
                raise ValueError("an existing key is required without newkey")
            key_path = key
            command.extend(["-key", str(key)])
        if curve is not None:
            command.extend(["-pkeyopt", f"ec_paramgen_curve:{curve}"])
        if usage is not None:
            command.extend(["-addext", f"keyUsage=critical,{usage}"])
        run(command, env=env)
        der_path = directory / f"{name}.der"
        run(
            [
                openssl,
                "x509",
                "-in",
                str(cert_path),
                "-outform",
                "DER",
                "-out",
                str(der_path),
            ],
            env=env,
        )
        records[name] = metadata(openssl, cert_path, env)
        print(f"fixture {name}: {cert_path.name}")

    rsa_subject = "/CN=NexusAI-RSA-Workstation"
    rsa_serial = "0x0102030405060708090a0b0c0d0e0f1011121314"
    certify(
        "rsa2048",
        subject=rsa_subject,
        serial=rsa_serial,
        newkey="rsa:2048",
    )
    certify(
        "rsa4096",
        subject="/CN=NexusAI-Recovery",
        serial="0x02030405060708090a0b0c0d0e0f101112131415",
        newkey="rsa:4096",
        not_before="20200101000000Z",
        not_after="20500101000000Z",
    )
    certify(
        "p256",
        subject="/CN=NexusAI-P256-Workstation",
        serial="0x030405060708090a0b0c0d0e0f10111213141516",
        newkey="ec",
        curve="P-256",
        usage="keyAgreement",
    )
    # The wrong certificate deliberately has the RSA recipient's issuer and
    # serial. OpenSSL therefore selects that RecipientInfo and its RSA-OAEP
    # operation fails with the wrong private key, rather than merely reporting
    # that no recipient certificate matched.
    certify(
        "wrong",
        subject=rsa_subject,
        serial=rsa_serial,
        newkey="rsa:2048",
    )

    certify(
        "rsa-no-ku",
        subject="/CN=NexusAI-RSA-No-KeyUsage",
        serial="0x21",
        key=directory / "rsa2048-key.pem",
        usage=None,
    )
    certify(
        "rsa-bad-ku",
        subject="/CN=NexusAI-RSA-Bad-KeyUsage",
        serial="0x22",
        key=directory / "rsa2048-key.pem",
        usage="digitalSignature",
    )
    certify(
        "p256-bad-ku",
        subject="/CN=NexusAI-P256-Bad-KeyUsage",
        serial="0x23",
        key=directory / "p256-key.pem",
        usage="keyEncipherment",
    )

    with (directory / "metadata.txt").open("w", encoding="utf-8") as output:
        for name in sorted(records):
            for field in sorted(records[name]):
                output.write(f"{name}.{field}={records[name][field]}\n")
    print(f"fixtures: PASS ({version})")


def decrypt_assertions(
    directory: Path,
    cms_name: str,
    plain_name: str,
    recipients: list[str],
    openssl: str,
    version: str,
) -> None:
    cms_path = directory / cms_name
    plaintext = (directory / plain_name).read_bytes()
    print(version)
    for name in recipients:
        if name not in RECIPIENTS:
            raise RuntimeError(f"unknown recipient: {name}")
        output_path = directory / f"decrypted-{name}.bin"
        result = subprocess.run(
            [
                openssl,
                "cms",
                "-decrypt",
                "-binary",
                "-inform",
                "DER",
                "-in",
                str(cms_path),
                "-recip",
                str(directory / f"{name}.pem"),
                "-inkey",
                str(directory / f"{name}-key.pem"),
                "-out",
                str(output_path),
            ],
            check=False,
            capture_output=True,
            text=True,
        )
        if result.returncode != 0:
            raise RuntimeError(
                f"OpenSSL decryption failed for {name}:\n"
                f"stdout:\n{result.stdout}\nstderr:\n{result.stderr}"
            )
        decrypted = output_path.read_bytes()
        if decrypted != plaintext:
            raise RuntimeError(f"plaintext mismatch for {name}")
        print(f"decrypt {name}: OK ({len(decrypted)} bytes, plaintext identical)")

    wrong_output = directory / "decrypted-wrong.bin"
    wrong = subprocess.run(
        [
            openssl,
            "cms",
            "-decrypt",
            "-binary",
            "-inform",
            "DER",
            "-in",
            str(cms_path),
            "-recip",
            str(directory / "wrong.pem"),
            "-inkey",
            str(directory / "wrong-key.pem"),
            "-out",
            str(wrong_output),
        ],
        check=False,
        capture_output=True,
        text=True,
    )
    if wrong.returncode == 0:
        raise RuntimeError("wrong private key unexpectedly decrypted the CMS object")
    print("decrypt wrong key: REFUSED as expected")
    if wrong.stderr.strip():
        print("wrong-key OpenSSL stderr:")
        print(wrong.stderr.strip())
    print(f"OpenSSL interop: PASS ({', '.join(recipients)}; wrong key refused)")


def full_sweep(openssl: str, version: str) -> int:
    target = os.environ.get("CMS_CHECK_HOST_TARGET", "aarch64-apple-darwin")
    cargo = os.environ.get("CARGO", "cargo")
    with tempfile.TemporaryDirectory(prefix="nexusai-cms-check-") as temporary:
        fixtures = Path(temporary)
        generate_fixtures(fixtures, openssl, version)
        env = os.environ.copy()
        env["CMS_CHECK_FIXTURE_DIR"] = str(fixtures)
        env["CMS_CHECK_OPENSSL"] = openssl
        command = [
            cargo,
            "test",
            "--locked",
            "--target",
            target,
            "--test",
            "x509_cert_info_tests",
            "mixed_recipient_openssl_interop",
            "--",
            "--exact",
            "--nocapture",
        ]
        print("+ " + " ".join(command), flush=True)
        return subprocess.run(command, cwd=ROOT, env=env, check=False).returncode  # nosemgrep: python.lang.security.audit.dangerous-subprocess-use-tainted-env-args.dangerous-subprocess-use-tainted-env-args -- host developer tool; binary path comes from the developer's own environment


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--fixtures-only", type=Path)
    parser.add_argument("--decrypt-only", type=Path)
    parser.add_argument("--cms", default="mixed.p7m")
    parser.add_argument("--plain", default="plaintext.bin")
    parser.add_argument("--recipients", default=",".join(RECIPIENTS))
    args = parser.parse_args()
    if args.fixtures_only is not None and args.decrypt_only is not None:
        parser.error("--fixtures-only and --decrypt-only are mutually exclusive")

    openssl, version = openssl3()
    if args.fixtures_only is not None:
        generate_fixtures(args.fixtures_only, openssl, version)
        return 0
    if args.decrypt_only is not None:
        recipients = [item for item in args.recipients.split(",") if item]
        if not recipients:
            parser.error("--recipients must not be empty")
        decrypt_assertions(
            args.decrypt_only,
            args.cms,
            args.plain,
            recipients,
            openssl,
            version,
        )
        return 0
    return full_sweep(openssl, version)


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (OSError, RuntimeError, ValueError) as error:
        print(f"cms_check.py: ERROR: {error}", file=sys.stderr)
        sys.exit(1)
