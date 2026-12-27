# Web search server for the device (SearXNG in Docker)

`web-search` on the device needs a search server that presents an ML-DSA-65
certificate. This starts the open source SearXNG behind nginx with one.

    tools/searxng/setup.sh                 # or: setup.sh <host name>

Needs Docker and OpenSSL 3.5 or later. It prints the four lines to type on the
device. Certificates and the access key are kept in `.state/searxng` (not in
git); running it again keeps the CA and the key.

- **DNS or proxy.** The device looks the host name up in DNS and dials port
  443. If your DNS does not know the name, use the printed `web-search proxy`
  line. While it is set, the device's other HTTPS clients use this proxy too,
  and it refuses every target but the search server. `web-search proxy off`
  ends it.
- **After a restart** the device may have lost the settings: type them again.
- **Clock.** The device must know the time to accept the certificate.
- **Privacy.** nginx keeps no access log, but SearXNG passes the words on to
  public search engines. Never search for patient data.
- **Wikipedia, Wikidata, OpenStreetMap** are left out until you give a contact
  address: `SEARXNG_CONTACT_URL=<url> tools/searxng/setup.sh`.

Stop: `docker compose -p nexusai-searxng down`

Tested 2026-12-27 in QEMU through the proxy. Not tested: a board, the DNS way.
