#!/usr/bin/env python3
"""Resolve the servers an image should trust at first boot (2026-12-06).

    make flash SERVER_ANCHORS="api.example.org" SERVER_PINS="10.0.0.5:8443"

writes one `<host> <kind> <sha256>` line per entry, the grammar of
/etc/agentic/server-pins.conf, to the file build.rs embeds in the kernel
(`NEXUSAI_SERVER_PINS_FILE`).  Board images run with a per-boot filesystem
key, so a pin typed at the console is gone after a reboot; a baked entry is
part of the kernel image and is covered by whatever signs that image.

Each entry is `host[:port]` (fetched now, port 443 by default) or
`host=<64 hex>` (taken as given, no network):

  --pin     kind 1: the server's own certificate.  A renewed certificate
            needs a new image.
  --anchor  kind 3: the CA certificate that issued the server's own, as the
            server sends it.  The device validates the chain up to it
            (docs/security/OUTBOUND_TLS_SERVER_AUTH.md).

A fetched server is verified against THIS machine's CA store and host name
first, so the hash recorded is one the build host already trusts.  For a
private server the build host cannot verify there is no unverified fetch:
give the hash as `host=<hex>`.  Every line is printed: it is a reviewed
build input (SOC 2 CC8.1, ISO 27001 A.8.32).
"""
import argparse
import hashlib
import re
import socket
import ssl
import sys
from pathlib import Path

KIND_LEAF = 1
KIND_CA = 3
KIND_REVOKED = 4
HOST_RE = re.compile(r"^[A-Za-z0-9]([A-Za-z0-9._-]{0,251}[A-Za-z0-9])?$")
HEX_RE = re.compile(r"^[0-9a-fA-F]{64}$")
# Signature algorithm OIDs a default (ML-DSA-65 only) image accepts in a chain.
ML_DSA_65_OID = bytes.fromhex("0609608648016503040312")


class BakeError(Exception):
    pass


def split_entry(entry: str) -> tuple[str, int, str | None]:
    """`host`, `host:port` or `host=<hex>` -> (host, port, hex or None)."""
    given = None
    if "=" in entry:
        entry, given = entry.split("=", 1)
        if not HEX_RE.match(given):
            raise BakeError(f"{entry}: hash must be 64 hex characters (SHA-256)")
        if set(given.lower()) <= {"0"} or set(given.lower()) <= {"f"}:
            raise BakeError(f"{entry}: degenerate hash")
    host, port = entry, 443
    if ":" in entry:
        host, port_text = entry.rsplit(":", 1)
        if given is not None or not port_text.isdigit() or not 0 < int(port_text) < 65536:
            raise BakeError(f"{entry}: bad port")
        port = int(port_text)
    if not HOST_RE.match(host):
        raise BakeError(f"{host!r}: not a host name or IPv4 address")
    return host, port, given.lower() if given else None


def fetch_chain(host: str, port: int) -> list[bytes]:
    """The certificates the server sends, leaf first, as DER."""
    ctx = ssl.create_default_context()
    try:
        with socket.create_connection((host, port), timeout=15) as sock:
            with ctx.wrap_socket(sock, server_hostname=host) as tls:
                return [bytes(der) for der in tls.get_unverified_chain()]
    except ssl.SSLCertVerificationError as err:
        raise BakeError(
            f"{host}:{port}: this machine does not trust the server ({err.verify_message}); "
            "fix that, or give the hash yourself as host=<64 hex>"
        ) from err
    except (OSError, ssl.SSLError) as err:
        raise BakeError(f"{host}:{port}: could not fetch the certificate chain ({err})") from err


def resolve(entry: str, kind: int) -> tuple[str, int, str, str]:
    """-> (host, kind, hex, note)."""
    host, port, given = split_entry(entry)
    if given:
        return host, kind, given, "hash given"
    chain = fetch_chain(host, port)
    if kind == KIND_LEAF:
        cert = chain[0]
    elif len(chain) < 2:
        raise BakeError(
            f"{host}:{port}: the server sends only its own certificate, so there is no CA "
            "certificate to anchor; use SERVER_PINS for this host"
        )
    else:
        cert = chain[1]
    note = "fetched, verified by this machine"
    if kind == KIND_CA and ML_DSA_65_OID not in chain[0]:
        note += "; classical chain: the device validates it only in a NEXUSAI_ALLOW_CLASSICAL=1 image"
    return host, kind, hashlib.sha256(cert).hexdigest(), note


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--out", required=True)
    parser.add_argument("--pin", action="append", default=[], help="host[:port] or host=<hex>; repeatable, space lists allowed")
    parser.add_argument("--anchor", action="append", default=[], help="host[:port] or host=<hex>; repeatable, space lists allowed")
    parser.add_argument("--revoke", action="append", default=[], help="<64 hex> SHA-256 of a revoked certificate (DER); repeatable, space lists allowed")
    args = parser.parse_args()

    lines, seen = [], set()
    try:
        for kind, groups in ((KIND_CA, args.anchor), (KIND_LEAF, args.pin)):
            for entry in " ".join(groups).split():
                host, kind, digest, note = resolve(entry, kind)
                line = f"{host} {kind} {digest}"
                if line not in seen:
                    seen.add(line)
                    lines.append(line)
                    what = "CA anchor" if kind == KIND_CA else "leaf pin"
                    print(f"server-pins: bake {what} {host} sha256={digest} ({note})")
        for digest in " ".join(args.revoke).split():
            digest = digest.lower()
            if not re.fullmatch(r"[0-9a-f]{64}", digest):
                raise BakeError(f"--revoke wants 64 hex characters, got {digest!r}")
            line = f"* {KIND_REVOKED} {digest}"
            if line not in seen:
                seen.add(line)
                lines.append(line)
                print(f"server-pins: bake REVOKED certificate sha256={digest}")
    except BakeError as err:
        print(f"server-pins: {err}", file=sys.stderr)
        return 1
    if not lines:
        print("server-pins: nothing to bake", file=sys.stderr)
        return 1
    out = Path(args.out)
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text("\n".join(lines) + "\n", encoding="utf-8")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
