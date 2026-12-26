#!/usr/bin/env python3
"""Bootstrap an EMPTY certsvc-e2e stack through the real service.

Needs `stack.py up` first.  Steps (all against the running stack, no direct
database writes, no pre-baked bundle):

 1. Offline root/signer ceremony: `certsvc signer-public-keys` exports the
    OpenBao-held signer PUBLIC keys; `mkbundle keygen` makes a dev root and
    `mkbundle signer` signs the signer certificate.  Root private seeds stay
    in ceremony/ on the host; the container gets signer.bin + root .pub only.
 2. Board-service TLS identity: a dev P-256 CA and an ML-DSA-65 leaf (SAN
    IP:10.0.2.2, IP:127.0.0.1, DNS:localhost) — a default kernel accepts only
    ML-DSA-65 server leaves (2026-12-03).  Pin = SHA-256(leaf DER), the
    hash `server_pin::verify_handshake_pin` computes (ServerPinKind::LeafCertSha256).
 3. Operator (`certsvc bootstrap --dev`), certsvc in portal mode, the
    operator creates two tenants in the portal (the main one + a second one
    whose bundle is the hostile "other tenant" file), admin + approver per
    tenant (`bootstrap --dev`, per-run random password + TOTP secret),
    `dev-issuer --dev` per tenant.  certsvc runs in full mode (board mTLS
    listener) from the start: the listener starts with no issuer and
    re-reads the issuing-CA trust per handshake, so no restart is needed.
 4. Main tenant: board enrolment, CSRs from host-made keys for the board
    identity (P-256), workstations ws1/ws2 (RSA-3072) and ws3 (P-256) and the
    recovery key (P-256); every request approved by the approver.  Second
    tenant: one recovery + one workstation.
 5. Wait for the scheduler's bundles, download the issued certificates from
    the portal (cross-checked against the bundle), write kernel.env.
"""

from __future__ import annotations

import argparse
import json
import re
import shutil
import subprocess
import sys
import time
import uuid

import flows
import nxcb
import stack
from common import (BOARD_SERIAL, GUEST_HOST_ALIAS, OTHER_TENANT_SLUG, OUT, RECIPIENTS,
                    TENANT_SLUG, E2EError, Portal, certsvc_cli, der_to_pem, genkey,
                    log, make_csr, mkbundle_path, new_user, openssl, out, save_json,
                    sha256_hex, stack_settings, write_private)


def ceremony() -> None:
    cdir = out("ceremony")
    cdir.mkdir(parents=True, exist_ok=True)
    mount = out("to-service")
    mk = mkbundle_path()
    certsvc_cli("signer-public-keys", "/e2e/signer")
    for suffix in ("ed25519.pub", "mldsa65.pub"):
        if not (mount / f"signer.{suffix}").exists():
            raise E2EError(f"signer-public-keys wrote no signer.{suffix}")
        shutil.copyfile(mount / f"signer.{suffix}", cdir / f"signer.{suffix}")
    subprocess.run([str(mk), "keygen", str(cdir / "root")], check=True)
    now = int(time.time())
    subprocess.run([str(mk), "signer", "--root", str(cdir / "root"), "--key", str(cdir / "signer"),
                    "--key-id", "1", "--not-before", str(now - 60),
                    "--not-after", str(now + 365 * 86400), "-o", str(cdir / "signer.bin")],
                   check=True)
    # Back to the service host: the signer certificate and the root PUBLIC
    # keys only; root.ed25519 / root.mldsa65 (private seeds) stay in ceremony/.
    for name in ("signer.bin", "root.ed25519.pub", "root.mldsa65.pub"):
        shutil.copyfile(cdir / name, mount / name)
        (mount / name).chmod(0o644)
    log("ceremony: dev root generated, signer certificate signed (key id 1, 365 days)")


def board_service_identity() -> str:
    sdir = out("service")
    sdir.mkdir(parents=True, exist_ok=True)
    ca_key, ca_crt = sdir / "board-service-ca.key.pem", sdir / "board-service-ca.crt.pem"
    key, csr, crt = (sdir / "board-service.key.pem", sdir / "board-service.csr.pem",
                     sdir / "board-service.crt.pem")
    genkey(ca_key, "p256")
    openssl("req", "-x509", "-new", "-key", str(ca_key), "-sha256", "-days", "30",
            "-subj", "/CN=NexusAI cert-e2e DEV board-service CA (disposable)",
            "-addext", "basicConstraints=critical,CA:TRUE",
            "-addext", "keyUsage=critical,keyCertSign,cRLSign", "-out", str(ca_crt))
    genkey(key, "mldsa65")
    make_csr(key, csr, "certsvc-e2e board service (DEV)")
    ext = sdir / "leaf.ext"
    ext.write_text(f"subjectAltName=IP:{GUEST_HOST_ALIAS},IP:127.0.0.1,DNS:localhost\n"
                   "basicConstraints=critical,CA:FALSE\n"
                   "keyUsage=critical,digitalSignature\n"
                   "extendedKeyUsage=serverAuth\n"
                   "subjectKeyIdentifier=hash\n"
                   "authorityKeyIdentifier=keyid:always\n")
    openssl("x509", "-req", "-in", str(csr), "-CA", str(ca_crt), "-CAkey", str(ca_key),
            "-CAcreateserial", "-sha256", "-days", "30", "-extfile", str(ext), "-out", str(crt))
    der = openssl("x509", "-in", str(crt), "-outform", "DER")
    (sdir / "board-service.crt.der").write_bytes(der)
    pin = sha256_hex(der)
    (sdir / "board-service.pin.sha256").write_text(pin + "\n")
    for p in sdir.iterdir():
        p.chmod(0o644)
    for name in ("board-service.crt.pem", "board-service.key.pem"):
        shutil.copyfile(sdir / name, out("to-service", name))
        out("to-service", name).chmod(0o644)
    log(f"board-service TLS leaf (ML-DSA-65) pin sha256(leaf DER) = {pin}")
    return pin


def bootstrap_user(users: dict, key: str, email: str, role: str, tenant: str | None) -> None:
    user = new_user(email, role, tenant)
    env = {
        "CERTSVC_BOOTSTRAP_EMAIL": email,
        "CERTSVC_BOOTSTRAP_PASSWORD": user["password"],
        "CERTSVC_BOOTSTRAP_TOTP_SECRET": user["totp_secret"],
        "CERTSVC_BOOTSTRAP_ROLE": role,
    }
    if tenant:
        env["CERTSVC_BOOTSTRAP_TENANT_ID"] = tenant
    certsvc_cli("bootstrap", "--dev", extra_env=env)
    users[key] = user
    save_json("users.json", users)


def tenant_ids(operator: Portal) -> dict[str, str]:
    status, _, html = operator.get("/portal/tenants")
    if status != 200:
        raise E2EError(f"tenants page HTTP {status}")
    pairs = re.findall(
        r"<summary>Update ([a-z0-9-]+)</summary>\s*<form method=\"post\" "
        r"action=\"/portal/tenants/([0-9a-f-]{36})/quota\"", html.decode())
    return dict(pairs)


def create_tenant(operator: Portal, slug: str, name: str) -> str:
    status, _, data = operator.post_form("/portal/tenants", {
        "slug": slug, "display_name": name, "plan": "standard",
        "board_quota": "4", "workstation_quota": "15"})
    if status not in (302, 303):
        raise E2EError(f"create tenant {slug}: HTTP {status} {data[:200]!r}")
    ids = tenant_ids(operator)
    if slug not in ids:
        raise E2EError(f"tenant {slug} not listed after creation")
    return ids[slug]


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.parse_args(argv)
    try:
        if out("state.json").exists():
            raise E2EError("state.json exists: this stack was already bootstrapped "
                           "(stack.py down --purge && stack.py up for a clean run)")
        settings = stack_settings()
        ports = settings["ports"]

        ceremony()
        pin = board_service_identity()

        users: dict = {}
        bootstrap_user(users, "operator", "operator@e2e.invalid", "operator", None)
        stack.service("full")
        operator = Portal("operator")
        tenant = create_tenant(operator, TENANT_SLUG, "E2E Hospital (dev)")
        other = create_tenant(operator, OTHER_TENANT_SLUG, "E2E Other Hospital (dev)")
        log(f"tenants: main {tenant}, other {other}")
        for prefix, tid in (("", tenant), ("other_", other)):
            bootstrap_user(users, f"{prefix}admin", f"{prefix}admin@e2e.invalid",
                           "hospital_admin", tid)
            bootstrap_user(users, f"{prefix}approver", f"{prefix}approver@e2e.invalid",
                           "hospital_approver", tid)
            print(certsvc_cli("dev-issuer", "--dev", tid, "shared").strip())

        state = {"tenant": tenant, "group": tenant, "other_tenant": other,
                 "board_serial": BOARD_SERIAL, "certs": {}, "pin_sha256": pin}
        admin, approver, _ = flows.tenant_admin(state)
        board = admin.post_json(f"/portal/api/tenants/{tenant}/boards", {
            "group_id": tenant, "board_serial": BOARD_SERIAL,
            "display_name": "cert-e2e QEMU board"})
        state["board_id"] = board["board_id"]

        genkey(out("device", "device.key.pem"), "p256")
        csr = make_csr(out("device", "device.key.pem"), out("device", "device.csr.pem"), "board")
        done = flows.issue(admin, approver, tenant, "board", csr, board_id=state["board_id"])
        state["board_cert"] = {"certificate_id": done["certificate_id"], "serial": done["serial"],
                               "status": "issued"}
        log(f"board identity issued, serial {done['serial']}")
        # Recovery last: the first bundle that can build then has everything.
        for name, (kind, key_type) in RECIPIENTS.items():
            genkey(out("recipients", f"{name}.key.pem"), key_type)
            csr = make_csr(out("recipients", f"{name}.key.pem"),
                           out("recipients", f"{name}.csr.pem"), f"e2e-{name}")
            done = flows.issue(admin, approver, tenant, kind, csr)
            state["certs"][name] = {"kind": kind, "key_type": key_type,
                                    "certificate_id": done["certificate_id"],
                                    "serial": done["serial"], "status": "issued",
                                    "wire_name": flows.recipient_wire_name(kind, done["certificate_id"])}
            log(f"{name} ({kind}, {key_type}) issued, serial {done['serial']}")
        flows.store_state(state)

        o_admin, o_approver, _ = flows.tenant_admin(state, "other")
        for name, kind in (("other-ws", "workstation"), ("other-recovery", "recovery")):
            genkey(out("other", f"{name}.key.pem"), "p256")
            csr = make_csr(out("other", f"{name}.key.pem"), out("other", f"{name}.csr.pem"),
                           f"e2e-{name}")
            flows.issue(o_admin, o_approver, other, kind, csr)

        wanted = {c["wire_name"] for c in state["certs"].values()}
        bundle = flows.wait_bundle(
            admin, tenant,
            lambda b: {n for _, n, _ in b.recipients} == wanted
            and flows.identity_from_bundle(b, BOARD_SERIAL) is not None,
            "the first complete main-tenant bundle")
        log(f"main bundle: {nxcb.summary(bundle)}")
        flows.wait_bundle(o_admin, other, lambda b: True, "the other-tenant bundle")
        state["first_seq"] = bundle.seq

        flows.adopt_identity(admin, tenant, bundle, state, "provisioned")
        for name, cert in state["certs"].items():
            der = flows.download_certificate(admin, tenant, cert["certificate_id"])
            if flows.recipient_from_bundle(bundle, cert["wire_name"]) != der:
                raise E2EError(f"{name}: the bundle does not carry the issued certificate")
            out("recipients", f"{name}.crt.pem").write_text(der_to_pem(der))
        # The issuing-CA certificates come from the bundle (the trust the
        # board receives); hostile_server.py verifies clients against them.
        for index, der in enumerate(bundle.ca):
            out("service", f"issuing-ca-{index}.crt.pem").write_text(der_to_pem(der))
        out("service", "issuing-cas.pem").write_text("".join(der_to_pem(d) for d in bundle.ca))
        flows.store_state(state)

        env = {
            "NEXUSAI_CERT_ROOT_ED25519_PUBKEY_PATH": str(out("ceremony", "root.ed25519.pub")),
            "NEXUSAI_CERT_ROOT_MLDSA65_PUBKEY_PATH": str(out("ceremony", "root.mldsa65.pub")),
            "NEXUSAI_CERT_TENANT": uuid.UUID(tenant).hex,
            "NEXUSAI_CERT_GROUP": uuid.UUID(tenant).hex,
            "NEXUSAI_CERT_SYNC_HOST": GUEST_HOST_ALIAS,
            "NEXUSAI_CERT_SYNC_PORT": str(ports["board"]),
            "NEXUSAI_CERT_SYNC_PIN_SHA256": pin,
            "NEXUSAI_TLS_CERT_PEM_PATH": str(out("device", "device.provisioned.crt.pem")),
            "NEXUSAI_TLS_KEY_PEM_PATH": str(out("device", "device.key.pem")),
            # The serial the service enrolled: the key the board looks up its
            # renewed identity certificate under (kernel Plan D Task 3).
            "NEXUSAI_CERT_BOARD_SERIAL": BOARD_SERIAL,
        }
        lines = ["# Generated by tools/cert_e2e/bootstrap.py for ONE disposable run.",
                 "# Shell- and make-includable.  Every value is a per-run dev value.",
                 *(f"{k}={v}" for k, v in env.items()), ""]
        (OUT / "kernel.env").write_text("\n".join(lines))
        save_json("kernel.json", env)
        log(f"bootstrap complete: seq {bundle.seq}; kernel build env in {OUT / 'kernel.env'}")
        print(json.dumps({"tenant": tenant, "other_tenant": other, "seq": bundle.seq,
                          "pin_sha256": pin}, indent=2))
    except (E2EError, subprocess.CalledProcessError) as error:
        print(f"cert-e2e: ERROR: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
