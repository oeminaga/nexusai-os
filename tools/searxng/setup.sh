#!/usr/bin/env bash
# Makes the certificates and access key once, starts SearXNG in Docker and
# prints what to type on the device.  Safe to run again: the CA and the key
# are kept.  Usage: ./setup.sh [host name]   (default search.home.arpa)
set -euo pipefail
cd "$(dirname "$0")"
STATE="${SEARCH_STATE:-$(cd ../.. && pwd)/.state/searxng}"
OPENSSL="${OPENSSL:-openssl}"
umask 077
mkdir -p "$STATE/tls" "$STATE/ca"
ENVF="$STATE/env"

old() { [ ! -f "$ENVF" ] || sed -n "s/^$1=//p" "$ENVF"; }
HOST="${1:-$(old SEARCH_HOST)}"; HOST="${HOST:-search.home.arpa}"
case "$HOST" in *[!A-Za-z0-9.-]*|.*|*.|-*) echo "bad host name: $HOST" >&2; exit 1;; esac
KEY="$(old SEARCH_KEY)"; KEY="${KEY:-$("$OPENSSL" rand -hex 24)}"
SECRET="$(old SEARXNG_SECRET)"; SECRET="${SECRET:-$("$OPENSSL" rand -hex 32)}"
PORT="${SEARCH_PORT:-$(old SEARCH_PORT)}"; PORT="${PORT:-443}"
PROXY="${PROXY_PORT:-$(old PROXY_PORT)}"; PROXY="${PROXY:-8118}"
# Wikipedia, Wikidata and OpenStreetMap want a contact address; without one
# SearXNG leaves these engines out.
CONTACT="${SEARXNG_CONTACT_URL:-$(old SEARXNG_CONTACT_URL)}"

"$OPENSSL" list -signature-algorithms 2>/dev/null | grep -qi 'ML-DSA-65' ||
  { echo "needs OpenSSL >= 3.5 (set OPENSSL=/path/to/openssl)" >&2; exit 1; }

cd "$STATE"
if [ ! -f ca/ca.pem ]; then
  "$OPENSSL" genpkey -algorithm ML-DSA-65 -out ca/ca.key
  "$OPENSSL" req -new -key ca/ca.key -subj "/CN=NexusAI search CA" -out ca/ca.csr
  printf 'basicConstraints=critical,CA:TRUE,pathlen:0\nkeyUsage=critical,keyCertSign,cRLSign\n' > ca/ca.ext
  "$OPENSSL" x509 -req -in ca/ca.csr -signkey ca/ca.key -days 3650 -extfile ca/ca.ext -out ca/ca.pem
fi
# A new server certificate each run; the device trusts the CA, so nothing
# changes there.
"$OPENSSL" genpkey -algorithm ML-DSA-65 -out tls/leaf.key
"$OPENSSL" req -new -key tls/leaf.key -subj "/CN=$HOST" -out ca/leaf.csr
printf 'basicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature\nextendedKeyUsage=serverAuth\nsubjectAltName=DNS:%s\n' "$HOST" > ca/leaf.ext
"$OPENSSL" x509 -req -in ca/leaf.csr -CA ca/ca.pem -CAkey ca/ca.key \
  -set_serial "0x$("$OPENSSL" rand -hex 8)" -days 825 -extfile ca/leaf.ext -out ca/leaf.pem
cat ca/leaf.pem ca/ca.pem > tls/chain.pem

cat > "$ENVF" <<ENV
SEARCH_HOST=$HOST
SEARCH_KEY=$KEY
SEARXNG_SECRET=$SECRET
SEARCH_PORT=$PORT
PROXY_PORT=$PROXY
SEARXNG_CONTACT_URL=$CONTACT
SEARCH_STATE=$STATE
ENV
cd - >/dev/null
docker compose --env-file "$ENVF" up -d --force-recreate

CA_HASH="$("$OPENSSL" x509 -in "$STATE/ca/ca.pem" -outform DER | "$OPENSSL" dgst -sha256 -r | cut -d' ' -f1)"
IP="$(ipconfig getifaddr en0 2>/dev/null || hostname -I 2>/dev/null | cut -d' ' -f1 || true)"
IP="${IP:-<IP address of this computer>}"
cat <<OUT

On the device:
  server-pin add-ca $HOST $CA_HASH
  web-search configure https://$HOST/search $KEY
  web-search proxy $IP:$PROXY
  web-search <words>

Leave the proxy line out when the network's DNS leads $HOST to this computer.
OUT
