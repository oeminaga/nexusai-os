#!/usr/bin/env bash
# Regenerates the DER certificates tests/x509_chain_tests.rs validates.
#
# Needs OpenSSL >= 3.5 (ML-DSA-65, -not_before/-not_after).  Every private
# key lives in a temporary directory and is deleted on exit: the fixtures are
# public certificates only.  Validity is fixed (2026-01-01 .. 2036-01-01
# unless a case says otherwise) and the tests pass their own clock, so the
# fixtures never age.  Signatures are randomized: a re-run changes the bytes,
# not the test results.
set -euo pipefail
OUT="$(cd "$(dirname "$0")" && pwd)"
OPENSSL="${OPENSSL:-openssl}"
W="$(mktemp -d)"
trap 'rm -rf "$W"' EXIT
cd "$W"

SIGOPT=   # extra `openssl x509` signing options (RSA-PSS cases set it)
NB=20260101000000Z
NA=20360101000000Z

key() { # key <name> <algorithm args...>
  local name=$1; shift
  "$OPENSSL" genpkey "$@" -out "$name.key" 2>/dev/null
}
ec()  { key "$1" -algorithm EC -pkeyopt ec_paramgen_curve:"${2:-P-256}"; }

# cert <name> <subject CN> <issuer name|self> <extension lines> [digest] [nb] [na]
cert() {
  local name=$1 cn=$2 issuer=$3 ext=$4 md=${5:-} nb=${6:-$NB} na=${7:-$NA}
  printf '%b\n' "$ext" > "$name.ext"
  "$OPENSSL" req -new -key "$name.key" -subj "/O=NexusAI test/CN=$cn" -out "$name.csr"
  local sign=(-CA "$issuer.pem" -CAkey "$issuer.key")
  [ "$issuer" = self ] && sign=(-signkey "$name.key")
  "$OPENSSL" x509 -req -in "$name.csr" "${sign[@]}" -set_serial "0x$(openssl rand -hex 8)" \
    -not_before "$nb" -not_after "$na" -extfile "$name.ext" ${md:+-$md} $SIGOPT \
    -out "$name.pem" 2>/dev/null
  "$OPENSSL" x509 -in "$name.pem" -outform der -out "$OUT/$name.der"
}

CA='basicConstraints=critical,CA:TRUE\nkeyUsage=critical,keyCertSign,cRLSign'
CA0='basicConstraints=critical,CA:TRUE,pathlen:0\nkeyUsage=critical,keyCertSign,cRLSign'
SAN='subjectAltName=DNS:device.example.test,DNS:*.wild.example.test,IP:192.0.2.7'
LEAF="basicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature\nextendedKeyUsage=serverAuth\n$SAN"

# ── ECDSA P-256 (the main matrix) ────────────────────────────────────────────
ec root;  cert root "Test Root" self "$CA" sha256
ec int;   cert int "Test Issuing CA" root "$CA0" sha256
ec leaf;  cert leaf device.example.test int "$LEAF" sha256
cp leaf.key leaf_sha384.key;   cert leaf_sha384 device.example.test int "$LEAF" sha384
cp leaf.key leaf_expired.key;  cert leaf_expired device.example.test int "$LEAF" sha256 20250101000000Z 20260201000000Z
cp leaf.key leaf_future.key;   cert leaf_future device.example.test int "$LEAF" sha256 20300101000000Z 20360101000000Z
cp leaf.key leaf_clientauth.key
cert leaf_clientauth device.example.test int "basicConstraints=critical,CA:FALSE\nextendedKeyUsage=clientAuth\n$SAN" sha256
cp leaf.key leaf_noku_sig.key
cert leaf_noku_sig device.example.test int "keyUsage=critical,keyEncipherment\n$SAN" sha256
cp leaf.key leaf_nosan.key
cert leaf_nosan device.example.test int "basicConstraints=critical,CA:FALSE\nextendedKeyUsage=serverAuth" sha256
cp leaf.key leaf_critical.key
cert leaf_critical device.example.test int "1.2.3.4.5=critical,DER:0500\n$SAN" sha256
cp leaf.key leaf_noncritical.key
cert leaf_noncritical device.example.test int "1.2.3.4.5=DER:0500\n$SAN" sha256

# A leaf (CA:FALSE) used as an issuer.
ec leaf_by_leaf; cert leaf_by_leaf device.example.test leaf "$LEAF" sha256
# A second CA under the pathlen:0 CA, and a leaf under that.
ec int2;      cert int2 "Test Deep CA" int "$CA" sha256
ec leaf_deep; cert leaf_deep device.example.test int2 "$LEAF" sha256
# CA without keyCertSign.
ec int_nosign; cert int_nosign "Test No-Sign CA" root "basicConstraints=critical,CA:TRUE\nkeyUsage=critical,digitalSignature" sha256
ec leaf_nosign; cert leaf_nosign device.example.test int_nosign "$LEAF" sha256
# CA restricted to client authentication.
ec int_client; cert int_client "Test Client CA" root "$CA\nextendedKeyUsage=clientAuth" sha256
ec leaf_client; cert leaf_client device.example.test int_client "$LEAF" sha256
# CA with name constraints.
ec int_nc; cert int_nc "Test Constrained CA" root "$CA\nnameConstraints=critical,permitted;DNS:.example.test" sha256
ec leaf_nc; cert leaf_nc device.example.test int_nc "$LEAF" sha256
# More name constraints: nc <case> <nameConstraints value> [extra ext lines].
nc() {
  ec "int_nc_$1"; cert "int_nc_$1" "Test Constrained CA $1" root "$CA\nnameConstraints=critical,$2${3:-}" sha256
  ec "leaf_nc_$1"; cert "leaf_nc_$1" device.example.test "int_nc_$1" "$LEAF" sha256
}
nc excl  'excluded;DNS:device.example.test'
nc other 'permitted;DNS:other.test'
nc ip    'permitted;DNS:example.test,permitted;IP:192.0.2.0/255.255.255.0'
nc ipbad 'permitted;IP:10.0.0.0/255.0.0.0'
nc wild  'excluded;DNS:a.wild.example.test'
nc email 'permitted;email:example.test'
nc dir   'permitted;dirName:nc_dn' '\n[nc_dn]\nO=NexusAI test'
# Expired CA.
ec int_expired; cert int_expired "Test Expired CA" root "$CA" sha256 20250101000000Z 20260201000000Z
ec leaf_under_expired; cert leaf_under_expired device.example.test int_expired "$LEAF" sha256
# Same subject as the issuing CA, a different key (never signed `leaf`).
ec fake_int; cert fake_int "Test Issuing CA" self "$CA" sha256

# ── Other algorithms ─────────────────────────────────────────────────────────
key rsa_root -algorithm RSA -pkeyopt rsa_keygen_bits:2048
cert rsa_root "Test RSA Root" self "$CA" sha256
for md in sha256 sha384 sha512; do
  key rsa_leaf_$md -algorithm RSA -pkeyopt rsa_keygen_bits:2048
  cert rsa_leaf_$md device.example.test rsa_root "$LEAF" $md
done
key rsa1024_root -algorithm RSA -pkeyopt rsa_keygen_bits:1024
cert rsa1024_root "Test Weak RSA Root" self "$CA" sha256
ec rsa1024_leaf; cert rsa1024_leaf device.example.test rsa1024_root "$LEAF" sha256

key ed_root -algorithm ED25519; cert ed_root "Test Ed25519 Root" self "$CA"
key ed_leaf -algorithm ED25519; cert ed_leaf device.example.test ed_root "$LEAF"

ec p384_root P-384; cert p384_root "Test P-384 Root" self "$CA" sha384
ec p384_leaf;       cert p384_leaf device.example.test p384_root "$LEAF" sha384
ec p384_int P-384;  cert p384_int "Test P-384 Issuing CA" p384_root "$CA0" sha384
ec p384_leaf_sha256 P-384; cert p384_leaf_sha256 device.example.test p384_int "$LEAF" sha256
ec p521_root P-521; cert p521_root "Test P-521 Root" self "$CA" sha512
ec p521_leaf;       cert p521_leaf device.example.test p521_root "$LEAF" sha512

# RSASSA-PSS certificate signatures (rsaEncryption keys), salt = digest length.
key rsa_pss_root -algorithm RSA -pkeyopt rsa_keygen_bits:2048
SIGOPT='-sigopt rsa_padding_mode:pss -sigopt rsa_pss_saltlen:32'
cert rsa_pss_root "Test RSA-PSS Root" self "$CA" sha256
ec rsa_pss_leaf_sha256; cert rsa_pss_leaf_sha256 device.example.test rsa_pss_root "$LEAF" sha256
SIGOPT='-sigopt rsa_padding_mode:pss -sigopt rsa_pss_saltlen:48'
ec rsa_pss_leaf_sha384; cert rsa_pss_leaf_sha384 device.example.test rsa_pss_root "$LEAF" sha384
SIGOPT='-sigopt rsa_padding_mode:pss -sigopt rsa_pss_saltlen:64'
ec rsa_pss_leaf_sha512; cert rsa_pss_leaf_sha512 device.example.test rsa_pss_root "$LEAF" sha512
SIGOPT=

key pq_root -algorithm ML-DSA-65; cert pq_root "Test ML-DSA Root" self "$CA"
key pq_int  -algorithm ML-DSA-65; cert pq_int "Test ML-DSA Issuing CA" pq_root "$CA0"
key pq_leaf -algorithm ML-DSA-65; cert pq_leaf device.example.test pq_int "$LEAF"

ls "$OUT"/*.der | wc -l
