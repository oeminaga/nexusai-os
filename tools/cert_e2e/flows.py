"""Portal/API flows shared by bootstrap.py, actions.py and hostile_server.py.

Every change goes through the real certsvc portal JSON API
(`/portal/api/tenants/<id>/...`) as the signed-in hospital admin, and every
issuance/renewal/revocation is approved by a DIFFERENT signed-in approver
(the default tenant policy is approval_mode = all).  Issued certificates are
fetched from the portal's certificate download
(`.../certificates/<id>/certificate.pem`) and cross-checked against the
signed bundle that carries them.
"""

from __future__ import annotations

import base64
import time
import uuid
from pathlib import Path

import nxcb
from common import (E2EError, Portal, cert_spki_der, der_to_pem, key_spki_der, load_json,
                    log, out, save_json)


def recipient_wire_name(kind: str, certificate_id: str) -> str:
    """certsvc's bundle recipient name (src/bundles.rs load_recipients)."""
    prefix = "r" if kind == "recovery" else "w"
    raw = uuid.UUID(certificate_id).bytes
    return f"{prefix}-" + base64.urlsafe_b64encode(raw).decode().rstrip("=")


def submit_and_approve(admin: Portal, approver: Portal, tenant: str, path: str,
                       body: dict) -> dict:
    pending = admin.post_json(f"/portal/api/tenants/{tenant}/{path}", body)
    if pending.get("status") != "pending":
        raise E2EError(f"{path}: expected a pending request, got {pending}")
    done = approver.post_json(
        f"/portal/api/tenants/{tenant}/requests/{pending['request_id']}/approve", {})
    if done.get("status") != "issued":
        raise E2EError(f"{path}: approval did not complete: {done}")
    return done


def issue(admin: Portal, approver: Portal, tenant: str, kind: str, csr_pem: str,
          board_id: str | None = None, group: str | None = None) -> dict:
    body = {"certificate_kind": kind, "group_id": group or tenant, "csr": csr_pem}
    if board_id:
        body["board_id"] = board_id
    return submit_and_approve(admin, approver, tenant, "requests/issue", body)


def latest_bundle(admin: Portal, tenant: str) -> bytes | None:
    status, _, data = admin.get(f"/portal/api/tenants/{tenant}/bundles/latest")
    if status == 404:
        return None
    if status != 200:
        raise E2EError(f"bundle download for {tenant}: HTTP {status}")
    return data


def save_bundle(raw: bytes, tenant: str, directory: Path | None = None) -> Path:
    bundle = nxcb.parse(raw)
    directory = directory or out("bundles")
    directory.mkdir(parents=True, exist_ok=True)
    path = directory / f"{tenant}-{bundle.seq}.nxcb"
    path.write_bytes(raw)
    if directory != out("bundles"):
        archive = out("bundles") / path.name
        archive.parent.mkdir(parents=True, exist_ok=True)
        archive.write_bytes(raw)
    return path


def wait_bundle(admin: Portal, tenant: str, predicate, what: str,
                timeout: float = 120.0) -> nxcb.Bundle:
    """Poll the portal's offline download until `predicate(bundle)` holds.

    Every distinct sequence seen is archived under bundles/ (the rollback
    file for hostile_server.py is one of these older real bundles).
    """
    deadline = time.time() + timeout
    last = None
    while time.time() < deadline:
        raw = latest_bundle(admin, tenant)
        if raw is not None:
            bundle = nxcb.parse(raw)
            save_bundle(raw, tenant)
            last = bundle
            if predicate(bundle):
                return bundle
        time.sleep(2)
    raise E2EError(f"timed out waiting for {what}; last bundle: "
                   f"{nxcb.summary(last) if last else 'none'}")


def identity_from_bundle(bundle: nxcb.Bundle, board_serial: str) -> bytes | None:
    for serial, der in bundle.identities:
        if serial == board_serial:
            return der
    return None


def download_certificate(portal: Portal, tenant: str, certificate_id: str) -> bytes:
    """The issued certificate (DER) from the portal's PEM download."""
    path = f"/portal/api/tenants/{tenant}/certificates/{certificate_id}/certificate.pem"
    status, headers, data = portal.get(path)
    if status != 200:
        raise E2EError(f"GET {path} -> HTTP {status}: {data[:200]!r}")
    if dict((k.lower(), v) for k, v in headers).get("cache-control") != "no-store":
        raise E2EError(f"GET {path}: certificate download is not no-store")
    text = data.decode("ascii")
    begin, end = "-----BEGIN CERTIFICATE-----", "-----END CERTIFICATE-----"
    if not text.startswith(begin) or text.count(begin) != 1 or end not in text \
            or "PRIVATE" in text:
        raise E2EError(f"GET {path}: not exactly one PEM certificate")
    return base64.b64decode("".join(text[len(begin):text.index(end)].split()))


def recipient_from_bundle(bundle: nxcb.Bundle, wire_name: str) -> bytes | None:
    for _, name, der in bundle.recipients:
        if name == wire_name:
            return der
    return None


def adopt_identity(admin: Portal, tenant: str, bundle: nxcb.Bundle, state: dict,
                   label: str) -> Path:
    """Download the current board identity certificate; check it is for our
    key and that `bundle` carries exactly it under the enrolled serial."""
    der = download_certificate(admin, tenant, state["board_cert"]["certificate_id"])
    if cert_spki_der(der) != key_spki_der(out("device", "device.key.pem")):
        raise E2EError("issued board identity certificate is not for the device key")
    if identity_from_bundle(bundle, state["board_serial"]) != der:
        raise E2EError(f"bundle seq {bundle.seq} does not carry the issued board identity "
                       f"under {state['board_serial']}")
    pem = der_to_pem(der)
    path = out("device", f"device.{label}.crt.pem")
    path.write_text(pem)
    out("device", "device.current.crt.pem").write_text(pem)
    return path


def tenant_admin(state: dict, which: str = "main") -> tuple[Portal, Portal, str]:
    tenant = state["tenant"] if which == "main" else state["other_tenant"]
    prefix = "" if which == "main" else "other_"
    return Portal(f"{prefix}admin"), Portal(f"{prefix}approver"), tenant


def load_state() -> dict:
    return load_json("state.json")


def store_state(state: dict) -> None:
    save_json("state.json", state)


def report(message: str) -> None:
    log(message)
