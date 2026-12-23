#!/usr/bin/env python3
"""Access tokens from a real authorization server, held against the device's
own check (2026-12-23, `make test-smart-keycloak`).

Starts Keycloak in a throw-away container, sets up what a hospital would (a
realm, two SMART scopes, one confidential app, one user), gets a token by
client credentials and one by authorization code with PKCE, writes the
settings file from the realm's published keys, and runs the kernel's check
(`smart_external_token` in tests/smart_rs_tests.rs) on each.  RS256, then
ES384.  Synthetic names and passwords only; nothing leaves this host except
the image pull.
"""

from __future__ import annotations

import base64
import hashlib
import html
import http.client
import json
import os
import pathlib
import re
import secrets
import subprocess
import sys
import tempfile
import time
import urllib.parse

ROOT = pathlib.Path(__file__).resolve().parents[2]
IMAGE = "quay.io/keycloak/keycloak@sha256:7e66a96e4739239070aeaf72e4c5decf0f7f682cfc725b9f7ea2b336eaba38b3"  # 26.8.2
PUBLIC = "https://login.hospital.example"  # what the server calls itself
ISSUER = PUBLIC + "/realms/clinical"
BASE = "https://monitor-12.hospital.example:8443/fhir"
REDIRECT = "https://rounds.hospital.example/callback"
APP, APP_KEY = "rounds-app", secrets.token_urlsafe(24)
ADMIN_PW, USER_PW = secrets.token_urlsafe(18), secrets.token_urlsafe(18)
CERT = "a1" * 32
SCOPES = ("system/Patient.rs", "user/Patient.rs")


class Server:
    def __init__(self, port: int):
        self.port = port
        self.admin = ""

    def call(self, method: str, path: str, body: bytes | None = None, headers: dict | None = None):
        c = http.client.HTTPConnection("127.0.0.1", self.port, timeout=30)
        try:
            c.request(method, path.removeprefix(PUBLIC), body, headers or {})
            r = c.getresponse()
            return r.status, r.headers, r.read()
        finally:
            c.close()

    def form(self, path: str, headers: dict | None = None, **fields):
        return self.call("POST", path, urllib.parse.urlencode(fields).encode(),
                         {"Content-Type": "application/x-www-form-urlencoded", **(headers or {})})

    def token(self, realm: str, **fields) -> str:
        st, _, body = self.form(f"/realms/{realm}/protocol/openid-connect/token", **fields)
        if st != 200:
            raise SystemExit(f"keycloak: no token ({st}): {body[:300]!r}")
        return json.loads(body)["access_token"]

    def rest(self, method: str, path: str, doc=None):
        st, headers, body = self.call(method, "/admin" + path, json.dumps(doc).encode() if doc is not None else None,
                                      {"Authorization": f"Bearer {self.admin}", "Content-Type": "application/json"})
        if st >= 300:
            raise SystemExit(f"keycloak: {method} {path}: {st} {body[:300]!r}")
        return headers.get("Location", "").rsplit("/", 1)[-1] or (json.loads(body) if body else None)


def set_up(kc: Server) -> str:
    kc.admin = kc.token("master", grant_type="password", client_id="admin-cli", username="admin", password=ADMIN_PW)
    kc.rest("POST", "/realms", {"realm": "clinical", "enabled": True})
    r = "/realms/clinical"
    kc.rest("POST", r + "/components", {
        "name": "es384", "providerId": "ecdsa-generated", "providerType": "org.keycloak.keys.KeyProvider",
        "config": {"ecdsaEllipticCurveKey": ["P-384"], "priority": ["50"]}})
    app = kc.rest("POST", r + "/clients", {
        "clientId": APP, "secret": APP_KEY, "publicClient": False, "standardFlowEnabled": True,
        "serviceAccountsEnabled": True, "redirectUris": [REDIRECT],
        "attributes": {"pkce.code.challenge.method": "S256"}})
    kc.rest("POST", f"{r}/clients/{app}/protocol-mappers/models", {
        "name": "device", "protocol": "openid-connect", "protocolMapper": "oidc-audience-mapper",
        "config": {"included.custom.audience": BASE, "access.token.claim": "true"}})
    for name in SCOPES:
        scope = kc.rest("POST", r + "/client-scopes", {
            "name": name, "protocol": "openid-connect", "attributes": {"include.in.token.scope": "true"}})
        kc.rest("PUT", f"{r}/clients/{app}/optional-client-scopes/{scope}")
    kc.rest("POST", r + "/users", {
        "username": "dr-test", "enabled": True, "firstName": "Test", "lastName": "Person",
        "email": "dr-test@hospital.example", "emailVerified": True,
        "credentials": [{"type": "password", "value": USER_PW, "temporary": False}]})
    return app


def sign_in(kc: Server) -> str:
    """Authorization code with PKCE, as the app and the browser would."""
    verifier = secrets.token_urlsafe(48)
    challenge = base64.urlsafe_b64encode(hashlib.sha256(verifier.encode()).digest()).rstrip(b"=").decode()
    st, headers, page = kc.call("GET", "/realms/clinical/protocol/openid-connect/auth?" + urllib.parse.urlencode({
        "response_type": "code", "client_id": APP, "redirect_uri": REDIRECT, "scope": "openid user/Patient.rs",
        "state": "s1", "aud": BASE, "code_challenge": challenge, "code_challenge_method": "S256"}))
    form = re.search(rb'action="([^"]+)"', page)
    if st != 200 or not form:
        raise SystemExit(f"keycloak: no sign-in page ({st})")
    cookies = "; ".join(c.split(";", 1)[0] for c in headers.get_all("Set-Cookie", []))
    st, headers, _ = kc.form(html.unescape(form[1].decode()), {"Cookie": cookies}, username="dr-test", password=USER_PW)
    back = urllib.parse.parse_qs(urllib.parse.urlsplit(headers.get("Location", "")).query)
    if st != 302 or "code" not in back:
        raise SystemExit(f"keycloak: the sign-in gave no code ({st})")
    return kc.token("clinical", grant_type="authorization_code", client_id=APP, client_secret=APP_KEY,
                    code=back["code"][0], redirect_uri=REDIRECT, code_verifier=verifier)


def settings(kc: Server) -> bytes:
    """The file an operator would write from the realm's published keys."""
    jwks = json.loads(kc.call("GET", "/realms/clinical/protocol/openid-connect/certs")[2])["keys"]
    keys = [{k: j[k] for k in ("kid", "alg", "n", "e", "x", "y") if k in j}
            for j in jwks if j["use"] == "sig" and j["alg"] in ("RS256", "ES384")]
    oidc = ISSUER + "/protocol/openid-connect"
    return json.dumps({
        "format": "nxsmart/1", "seq": 1, "base_url": BASE, "issuer": ISSUER,
        "authorization_endpoint": oidc + "/auth", "token_endpoint": oidc + "/token",
        "capabilities": ["launch-standalone", "client-confidential-symmetric", "permission-user", "permission-v2"],
        "grants": ["authorization_code", "client_credentials"], "max_token_seconds": 300,
        "keys": keys, "clients": [{"id": APP, "certs": [CERT]}]}).encode()


def show(token: str) -> str:
    """Header and claims, without the person's name."""
    part = lambda i: json.loads(base64.urlsafe_b64decode(token.split(".")[i] + "=="))
    claims = {k: v for k, v in part(1).items() if k in ("iss", "aud", "azp", "client_id", "scope", "typ", "iat", "exp")}
    return f"{part(0)} {claims}"


def main() -> int:
    out = subprocess.run(["cargo", "test", "--locked", "--target", "host-tuple", "--test", "smart_rs_tests",
                          "--no-run", "--message-format=json"], cwd=ROOT, check=True, stdout=subprocess.PIPE,
                         stderr=subprocess.DEVNULL).stdout
    test = next(m["executable"] for m in map(json.loads, out.splitlines())
                if m.get("executable") and m["target"]["name"] == "smart_rs_tests")
    name = f"nexusai-smart-keycloak-{os.getpid()}"
    subprocess.run(["docker", "run", "-d", "--rm", "--name", name, "-p", "127.0.0.1::8080",
                    "-e", "KC_BOOTSTRAP_ADMIN_USERNAME=admin", "-e", "KC_BOOTSTRAP_ADMIN_PASSWORD",
                    IMAGE, "start-dev", f"--hostname={PUBLIC}"],
                   check=True, stdout=subprocess.DEVNULL, env=dict(os.environ, KC_BOOTSTRAP_ADMIN_PASSWORD=ADMIN_PW))
    failed = 0
    try:
        port = int(subprocess.check_output(["docker", "port", name, "8080/tcp"], text=True).split(":")[-1])
        kc = Server(port)
        for _ in range(240):
            try:
                if kc.call("GET", "/realms/master")[0] == 200:
                    break
            except (OSError, http.client.HTTPException):
                pass
            time.sleep(1)
        else:
            raise SystemExit("keycloak: did not start")
        app = set_up(kc)
        with tempfile.TemporaryDirectory() as tmp:
            conf, tok = pathlib.Path(tmp, "smart.conf"), pathlib.Path(tmp, "token")
            conf.write_bytes(settings(kc))

            def check(label: str, token: str, want: str) -> None:
                nonlocal failed
                tok.write_text(token)
                r = subprocess.run([test, "smart_external_token", "--ignored", "--nocapture"], capture_output=True, text=True,
                                   env=dict(os.environ, SMART_CONF=str(conf), SMART_TOKEN=str(tok),
                                            SMART_CERT=CERT, SMART_WANT=want))
                ok = r.returncode == 0 and "1 passed" in r.stdout
                failed += not ok
                print(f"  [{'PASS' if ok else 'FAIL'}] {label} -> {want}")
                if not ok:
                    print(show(token), r.stderr[-600:], sep="\n")

            for alg in ("RS256", "ES384"):
                now = kc.rest("GET", f"/realms/clinical/clients/{app}")
                now["attributes"]["access.token.signed.response.alg"] = alg
                kc.rest("PUT", f"/realms/clinical/clients/{app}", now)
                service = kc.token("clinical", grant_type="client_credentials", client_id=APP,
                                   client_secret=APP_KEY, scope="system/Patient.rs")
                print(show(service))
                assert show(service).startswith("{'alg': '" + alg), "the server signed with another algorithm"
                check(f"{alg}, client credentials", service, "ok:Patient")
                person = sign_in(kc)
                print(show(person))
                check(f"{alg}, authorization code with PKCE", person, "ok:Patient")
                i = person.rindex(".") + 9
                check(f"{alg}, one changed character",
                      person[:i] + ("A" if person[i] != "A" else "B") + person[i + 1:], "signature")
    finally:
        subprocess.run(["docker", "rm", "-f", name], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    print("smart-keycloak:", "FAIL" if failed else "PASS")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
