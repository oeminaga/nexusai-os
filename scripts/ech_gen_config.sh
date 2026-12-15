#!/usr/bin/env bash
# ech_gen_config.sh — generate the ECH key pair + TLS cert for an
# ECH-enabled (RFC 9849) web-search endpoint, and print the exact
# NexusAI device console commands to use them.
#
# Requires OpenSSL 4.0+ (ECH support).  Point OPENSSL at the binary when
# it is not on PATH, e.g.:
#   OPENSSL=/opt/homebrew/opt/openssl@4/bin/openssl ./scripts/ech_gen_config.sh \
#       public.example.com /tmp/ech
#
# Args:
#   $1  public_name  — the name clients put in the OUTER ClientHello (the
#                      "cover" name visible to the network), e.g. the CDN-ish
#                      front name of your server.
#   $2  outdir       — where to write echconfig.pem + server cert/key.
#   $3  max_name_len — optional; longest backend (inner) name (default 64).
#
# Outputs (in <outdir>):
#   echconfig.pem  — ECH private key + ECHConfig (KEEP SECRET — this is the
#                    server-side ECH key; install it into your TLS
#                    terminator: s_server -ech_key, lighttpd ssl.ech.keyfile,
#                    etc.)
#   server.crt     — self-signed leaf for the endpoint (P-256, 30 days)
#   server.key     — its private key (KEEP SECRET)
#
# Then on the device console:
#   server-pin add <host> <leaf-sha256>     (printed below)
#   web-search configure https://<host>
#   web-search ech-config <base64>          (printed below)

set -euo pipefail

OPENSSL="${OPENSSL:-openssl}"
PUBLIC_NAME="${1:?usage: ech_gen_config.sh <public_name> <outdir> [max_name_len]}"
OUTDIR="${2:?usage: ech_gen_config.sh <public_name> <outdir> [max_name_len]}"
MAXNL="${3:-64}"

if ! "$OPENSSL" version | grep -qE 'OpenSSL [4-9]'; then
    echo "error: need OpenSSL 4.0+ (found: $("$OPENSSL" version))" >&2
    echo "       macOS: brew install openssl@4 && OPENSSL=/opt/homebrew/opt/openssl@4/bin/openssl $0 $*" >&2
    echo "       or build from source: https://github.com/openssl/openssl (ECH needs >= 4.0.0)" >&2
    exit 1
fi

mkdir -p "$OUTDIR"
chmod 700 "$OUTDIR"

echo "== generating ECH key pair (RFC 9849, public_name=$PUBLIC_NAME) =="
"$OPENSSL" ech \
    -out "$OUTDIR/echconfig.pem" \
    -public_name "$PUBLIC_NAME" \
    -max_name_len "$MAXNL" \
    -suite "0x20,1,1" \
    -ech_version 0xfe0d
chmod 600 "$OUTDIR/echconfig.pem"

echo "== generating self-signed P-256 leaf cert (30 days) =="
"$OPENSSL" req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes \
    -keyout "$OUTDIR/server.key" -out "$OUTDIR/server.crt" \
    -subj "/CN=$PUBLIC_NAME" -days 30
chmod 600 "$OUTDIR/server.key"

FP=$("$OPENSSL" x509 -in "$OUTDIR/server.crt" -outform DER | shasum -a 256 | awk '{print $1}')
ECH_B64=$(awk '/BEGIN ECHCONFIG/{f=1;next} /END ECHCONFIG/{f=0} f' "$OUTDIR/echconfig.pem" | tr -d '\n')

cat <<EOF

== done.  Files:
   $OUTDIR/echconfig.pem   (ECH key pair — install in your TLS terminator, keep secret)
   $OUTDIR/server.key      (TLS key — keep secret)
   $OUTDIR/server.crt      (TLS leaf cert)

== NexusAI device console commands (endpoint host = your inner/real name):
   server-pin add <HOST> $FP
   web-search configure https://<HOST>
   web-search ech-config $ECH_B64
   web-search status

Optional, to also hide the device IP:
   web-search proxy <proxy-host:port>

Quick local smoke test of the terminator before pointing the device at it:
   $OPENSSL s_server -accept 443 -cert $OUTDIR/server.crt \\
       -key $OUTDIR/server.key -ech_key $OUTDIR/echconfig.pem -tls1_3 -WWW
EOF
