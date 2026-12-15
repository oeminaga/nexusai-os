#!/usr/bin/env python3
import argparse
import hashlib
import socket
import ssl
from pathlib import Path


def resolve_ip(host: str) -> str | None:
    try:
        return socket.gethostbyname(host)
    except OSError:
        return None


def fetch_leaf_cert_sha256(host: str, connect_host: str | None = None) -> str | None:
    ctx = ssl.create_default_context()
    target = connect_host or host
    with socket.create_connection((target, 443), timeout=10) as sock:
        with ctx.wrap_socket(sock, server_hostname=host) as ssock:
            der = ssock.getpeercert(binary_form=True)
            return hashlib.sha256(der).hexdigest()


def write_text(path: Path, text: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")


def stage_pin_file(agent_dir: Path, pin_text: str) -> None:
    """Write server-pins.conf and, when NEXUSAI_PIN_SIGNING_KEY names an
    Ed25519 key, its NXSC signature (KEYS-10, 2026-09-29).  Unsigned files
    are only honoured by DEV_FEATURE=dev-config-overrides builds."""
    import os
    import sys
    import time

    path = agent_dir / "server-pins.conf"
    write_text(path, pin_text)
    key_path = os.environ.get("NEXUSAI_PIN_SIGNING_KEY", "")
    if not key_path:
        print("staged server-pins.conf UNSIGNED (honoured only by dev-config-overrides builds)")
        return
    mldsa_path = os.environ.get("NEXUSAI_PIN_MLDSA65_KEY", "")
    allow_classical = os.environ.get("NEXUSAI_ALLOW_CLASSICAL") == "1"
    if not mldsa_path and not allow_classical:
        raise SystemExit("hybrid pin signing needs NEXUSAI_PIN_MLDSA65_KEY (or NEXUSAI_ALLOW_CLASSICAL=1 migration)")
    sys.path.insert(0, str(Path(__file__).resolve().parent))
    import sign_config

    record = sign_config.sign_detached(
        path.read_bytes(),
        "/etc/agentic/server-pins.conf",
        sign_config.ROLE_TAGS["pin-manifest"],
        int(time.time()),
        sign_config.load_private_key(Path(key_path)),
        Path(mldsa_path) if mldsa_path else None,
        allow_classical,
    )
    Path(str(path) + ".sig").write_bytes(record)
    print("staged server-pins.conf.sig (pin-manifest role)")


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--root", required=True)
    parser.add_argument("--provider", required=True)
    parser.add_argument("--host", default="")
    parser.add_argument("--openai-host", default="api.openai.com")
    parser.add_argument("--deployment", default="gpt-4o-mini")
    parser.add_argument("--model", default="gpt-4o-mini")
    parser.add_argument("--api-version", default="2024-08-01-preview")
    parser.add_argument("--api-key", default="")
    parser.add_argument("--config", default="")
    args = parser.parse_args()

    root = Path(args.root)
    agent_dir = root / "etc" / "agentic"
    remote_host = args.host
    remote_ip = ""
    if not remote_host and args.config:
        config_text = Path(args.config).read_text(encoding="utf-8")
        for line in config_text.splitlines():
            if line.startswith("host="):
                remote_host = line.split("=", 1)[1].strip()
            elif line.startswith("host_ip="):
                remote_ip = line.split("=", 1)[1].strip()

    if not remote_host:
        raise SystemExit("could not determine remote host for pin staging")

    if args.config and not args.api_key:
        cert_hash = fetch_leaf_cert_sha256(remote_host, remote_ip or None)
        if cert_hash:
            pin_text = f"strict on\n{remote_host} 1 {cert_hash}\n"
            stage_pin_file(agent_dir, pin_text)
            print(f"staged server-pins.conf host={remote_host} sha256={cert_hash}")
        else:
            print(f"staged server-pins.conf skipped host={remote_host} (cert unavailable)")
        print(f"staged server-pins.conf from existing config={args.config}")
        return 0

    if args.provider == "openai":
        remote_host = remote_host or args.openai_host
        conf = [
            "enabled=1",
            "provider=openai",
            f"host={remote_host}",
        ]
        resolved_ip = resolve_ip(remote_host)
        if resolved_ip:
            conf.append(f"host_ip={resolved_ip}")
        conf.extend([
            f"model={args.model}",
            f"api_key={args.api_key}",
            "",
        ])
    else:
        conf = [
            "enabled=1",
            "provider=azure-openai",
            f"host={remote_host}",
        ]
        resolved_ip = resolve_ip(remote_host)
        if resolved_ip:
            conf.append(f"host_ip={resolved_ip}")
        conf.extend([
            f"deployment={args.deployment}",
            f"api_version={args.api_version}",
            f"api_key={args.api_key}",
            "",
        ])

    write_text(agent_dir / "llm-remote.conf", "\n".join(conf))

    cert_hash = fetch_leaf_cert_sha256(remote_host, remote_ip or resolve_ip(remote_host))
    if cert_hash:
        pin_text = f"strict on\n{remote_host} 1 {cert_hash}\n"
        stage_pin_file(agent_dir, pin_text)
        print(f"staged server-pins.conf host={remote_host} sha256={cert_hash}")
    else:
        print(f"staged server-pins.conf skipped host={remote_host} (cert unavailable)")

    print(
        "staged llm-remote.conf "
        f"provider={args.provider} host={remote_host} "
        f"host_ip={resolved_ip or 'none'}"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
