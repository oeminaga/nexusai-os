# certsvc serving policy (production gate "OpenBao hardening", UCF CR-008).
# Frameworks: SOC 2 CC6.1 (logical access, least privilege), CC6.6 (only
# the boundary paths the service needs), CC6.7 (key material never leaves
# OpenBao: no export, no key config), ISO 27001 A.5.17 (authentication
# information: an AppRole token bound to this policy instead of a static
# root token), A.8.24 (use of cryptography: transit sign/decrypt only).
#
# Attach to the certsvc AppRole with token_no_default_policy=true, so this
# file is the WHOLE grant (scripts/test-hardened.sh does; the "default"
# policy would add cubbyhole, sys/capabilities-self and more).
#
# Every path below is a request site of the SERVING process; the table in
# the README section "OpenBao hardening" maps each one to the code.  There is
# deliberately NO grant on sys/*, on mount or role creation, on
# transit/encrypt, on transit key config/export/rotate, or on KV writes:
# those are `certsvc openbao-provision` steps (ruling 1) run once with a
# privileged token certsvc never stores.  Wildcards are limited to the
# tenant segment of the nested sub-CA mounts `pki-tenant/+` and the `+` role
# segment; `certsvc issuer register` and register_external_issuer refuse any
# other mount or role name under prod (ruling 2).
#
# OpenBao's `+` matches a WHOLE path segment only (review fix round 1,
# proven on OpenBao 2.4.0: a `pki-tenant-+/revoke` grant answered 403 on
# `pki-tenant-<id>/revoke`, `pki-tenant/+/revoke` allowed
# `pki-tenant/<id>/revoke`).  That is why the sub-CA mounts are nested,
# `pki-tenant/<tenant uuid, simple form>`.
#
# `<mount>/ca/pem` is also served unauthenticated by the PKI engine; the
# grant below documents the request site and keeps working if that
# endpoint is ever moved behind authentication.
#
# The transit and KV names are the certsvc defaults
# (CERTSVC_BUNDLE_TRANSIT_*).  If you change them, change them here too.

# --- PKI: issue (src/openbao.rs OpenBaoClient::sign) ------------------------
path "pki-shared/sign/+" {
  capabilities = ["update"]
}
path "pki-tenant/+/sign/+" {
  capabilities = ["update"]
}

# --- PKI: revoke (src/openbao.rs OpenBaoClient::revoke) ---------------------
path "pki-shared/revoke" {
  capabilities = ["update"]
}
path "pki-tenant/+/revoke" {
  capabilities = ["update"]
}

# --- PKI: read the issuing CA (src/openbao.rs register_issuer) --------------
path "pki-shared/ca/pem" {
  capabilities = ["read"]
}
path "pki-tenant/+/ca/pem" {
  capabilities = ["read"]
}

# --- Bundle signer (src/signer.rs) -------------------------------------------
# Ed25519 bundle signature (BundleSigner::sign).
path "transit/sign/certsvc-bundle-ed25519" {
  capabilities = ["update"]
}
# Public half of the Ed25519 key (ed25519_public_key, verify_provisioned).
path "transit/keys/certsvc-bundle-ed25519" {
  capabilities = ["read"]
}
# Unwrap the ML-DSA-65 seed for signing (unwrapped_seed).
path "transit/decrypt/certsvc-bundle-seed-wrap" {
  capabilities = ["update"]
}
# The wrapped seed (stored_ciphertext): read only, never written by serving.
path "certsvc-bundle/data/signer" {
  capabilities = ["read"]
}

# --- Own token (src/openbao_auth.rs) -----------------------------------------
# Start-up root-policy refusal (refuse_root).
path "auth/token/lookup-self" {
  capabilities = ["read"]
}
# Renewal at 2/3 of the TTL (TokenSource::token).
path "auth/token/renew-self" {
  capabilities = ["update"]
}
# auth/approle/login needs no grant (it is unauthenticated by design).
