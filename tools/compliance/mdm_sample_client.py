#!/usr/bin/env python3
"""
Sample MDM integration for the NexusAI OS management API.

Frameworks: SOC2 CC6.1, ISO 27001 A.5.16 + A.8.5,
            HIPAA §164.308(a)(3) + §164.312(d), IEC 81001-5-1 §5.4.1.

Demonstrates BOTH integration paths an MDM platform can use:

    REST     — typed endpoints documented by docs/api/openapi.yaml
    GraphQL  — persisted-query endpoint (docs/api/schema.graphql)

Each call uses the same mTLS client cert.  Pick whichever path fits the
MDM's existing patterns better; the device serves both off the same
HTTPS server (src/kernel/mgmt_api.rs) with the same scope-bitmask RBAC.

Dependencies:
    pip install requests

Usage:
    python3 mdm_sample_client.py \
        --device sensor-01.local:443 \
        --client-cert ./pki/admin.crt.pem \
        --client-key  ./pki/admin.key.pem \
        --ca-cert     ./pki/ca.crt.pem \
        --action      status        # or audit / quote / openapi / graphql-status
"""
from __future__ import annotations

import argparse
import json
import secrets
import ssl
import sys
from typing import Any, Dict
from urllib.parse import urlencode

try:
    import requests
except ImportError:
    print(
        "error: missing dependency `requests`. install with:\n"
        "    pip install requests",
        file=sys.stderr,
    )
    sys.exit(2)


# ─── Helpers ────────────────────────────────────────────────────────────────


def make_session(client_cert: str, client_key: str, ca_cert: str) -> requests.Session:
    """Return a requests.Session pre-configured with mTLS."""
    s = requests.Session()
    s.cert = (client_cert, client_key)
    s.verify = ca_cert
    return s


def get_url(device: str, path: str) -> str:
    return f"https://{device}{path}"


# ─── REST calls ─────────────────────────────────────────────────────────────


def rest_status(s: requests.Session, device: str) -> Dict[str, Any]:
    r = s.get(get_url(device, "/api/v1/status"), timeout=10)
    r.raise_for_status()
    return r.json()


def rest_audit(s: requests.Session, device: str, count: int = 100) -> Dict[str, Any]:
    r = s.get(
        get_url(device, "/api/v1/audit"),
        params={"count": count},
        timeout=15,
    )
    r.raise_for_status()
    return r.json()


def rest_attest_pubkey(s: requests.Session, device: str) -> Dict[str, Any]:
    r = s.get(get_url(device, "/api/v1/attest/pubkey"), timeout=10)
    r.raise_for_status()
    return r.json()


def rest_attest_quote(s: requests.Session, device: str, nonce_hex: str) -> Dict[str, Any]:
    r = s.post(
        get_url(device, "/api/v1/attest/quote"),
        json={"nonce_hex": nonce_hex},
        timeout=15,
    )
    r.raise_for_status()
    return r.json()


def rest_openapi(s: requests.Session, device: str) -> str:
    """Fetch the device's OpenAPI spec for runtime discovery."""
    r = s.get(get_url(device, "/api/v1/openapi.yaml"), timeout=10)
    r.raise_for_status()
    return r.text


# ─── GraphQL calls (persisted-query envelope) ───────────────────────────────


def graphql(s: requests.Session, device: str, op_name: str, variables: Dict[str, Any] | None = None) -> Dict[str, Any]:
    """
    Send a GraphQL persisted-query request.  The kernel ignores any
    `query` string and dispatches solely by operationName, so we omit
    it.  External MDMs that prefer to send the SDL-equivalent query
    string for client-side type-checking can include it; the server
    will not error on it but will not parse it either.
    """
    payload = {"operationName": op_name}
    if variables:
        payload["variables"] = variables
    r = s.post(
        get_url(device, "/graphql"),
        json=payload,
        timeout=15,
    )
    r.raise_for_status()
    return r.json()


# ─── End-to-end flow examples ───────────────────────────────────────────────


def flow_status(s: requests.Session, device: str) -> None:
    print("REST    /api/v1/status:")
    print(json.dumps(rest_status(s, device), indent=2))
    print()
    print("GraphQL DeviceStatus:")
    print(json.dumps(graphql(s, device, "DeviceStatus"), indent=2))


def flow_audit(s: requests.Session, device: str, count: int) -> None:
    print(f"REST    /api/v1/audit?count={count}:")
    rest = rest_audit(s, device, count=count)
    print(f"  fetched {len(rest.get('entries', []))} entries")
    print()
    print("GraphQL AuditEntries:")
    gq = graphql(s, device, "AuditEntries", variables={"count": count})
    entries = gq.get("data", {}).get("auditEntries", [])
    print(f"  fetched {len(entries)} entries")


def flow_attest_quote(s: requests.Session, device: str) -> None:
    nonce_hex = secrets.token_hex(8)  # 8 bytes = 16 hex chars
    print(f"REST    /api/v1/attest/quote (nonce={nonce_hex}):")
    print(json.dumps(rest_attest_quote(s, device, nonce_hex), indent=2))
    print()
    print(f"GraphQL AttestationQuote (nonce={nonce_hex}):")
    print(json.dumps(graphql(s, device, "AttestationQuote", variables={"nonceHex": nonce_hex}), indent=2))


def flow_discovery(s: requests.Session, device: str) -> None:
    spec = rest_openapi(s, device)
    print(f"OpenAPI spec: {len(spec)} bytes")
    # Print just the first few lines so the operator can confirm it's valid YAML
    print()
    for line in spec.splitlines()[:20]:
        print(f"  | {line}")


# ─── CLI ────────────────────────────────────────────────────────────────────


ACTIONS = {
    "status": flow_status,
    "audit": lambda s, d: flow_audit(s, d, 50),
    "quote": flow_attest_quote,
    "openapi": flow_discovery,
}


def main() -> None:
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--device", required=True, help="hostname:port (e.g. sensor-01.local:443)")
    p.add_argument("--client-cert", required=True)
    p.add_argument("--client-key", required=True)
    p.add_argument("--ca-cert", required=True)
    p.add_argument(
        "--action",
        required=True,
        choices=sorted(ACTIONS.keys()),
        help="Pick a flow to demonstrate.",
    )
    args = p.parse_args()

    s = make_session(args.client_cert, args.client_key, args.ca_cert)
    fn = ACTIONS[args.action]
    fn(s, args.device)


if __name__ == "__main__":
    main()
