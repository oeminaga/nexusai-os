# Remote LLM endpoints

## Configuration

- `llm remote key|claude|gemini <api_key> [model]` — OpenAI, Claude or Gemini.
- `llm remote configure <host> <deployment> <api_version> <api_key>` — Azure OpenAI.
- `llm remote select <deployment-or-model> [api_version]` — switch model, keep host+key.
- `llm remote host <hostname> [a.b.c.d]` — switch endpoint (optional pinned IP).
- `llm remote status` — show config (host, deployment, provider — never the key).

## Routing priority

- `llm priority status` — show current mode.
- `llm priority remote-first|local-first|remote-only|local-only` — set it
  (persists to `nexusai.conf`).

remote-first is the default: chat and agent turns try the remote endpoint
first and fall back to the local primary model.

## Persistence caveat

The remote config is written to `/etc/agentic/llm-remote.conf`. The on-device
filesystem is encrypted with a per-boot random key unless the image was built
with the provisioned-hmac persistence strategy — so on a default board image
the remote config is GONE after reboot and chat silently falls back to the
local model. If answers suddenly get worse after a reboot, run `llm route`
and `llm remote status` first.

Keys are runtime-owned secrets: they are never baked into an image, never
committed, and never echoed by `llm remote status`.

## Privacy gate

Every remote call passes the HIPAA validation gate; each step is captured in
the audit chain. Do not send PHI to endpoints that are not covered by your
deployment's agreements.
