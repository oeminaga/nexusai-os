#!/usr/bin/env python3
"""
NexusAI audit-log shipper — reference implementation for Loki / Grafana Cloud.

Reads JSON-Lines audit entries (one per line) from stdin OR a file path.
Ships them to a Loki push endpoint with appropriate labels for the alert
rule library (docs/compliance/SIEM_ALERT_RULES.md).

Frameworks: SOC2 CC7.2, ISO 27001 A.8.15-A.8.16, HIPAA §164.308(a)(1)(ii)(D),
IEC 81001-5-1 §9.5.

Usage:
    cat audit.jsonl | python3 tools/compliance/log_shipper.py
    LOKI_URL=https://logs.example.com/loki/api/v1/push \\
    LOKI_TENANT=nexusai-prod \\
    DEVICE_ID=mri-room-3 \\
        python3 tools/compliance/log_shipper.py audit.jsonl

Env:
    LOKI_URL          required; Loki push endpoint
    LOKI_TENANT       optional; X-Scope-OrgID header for multi-tenant
    LOKI_USERNAME     optional; basic-auth user
    LOKI_PASSWORD     optional; basic-auth pass
    DEVICE_ID         required; physical device identifier (label)
    BATCH_SIZE        default 500
    BATCH_INTERVAL_S  default 5
"""
from __future__ import annotations
import argparse, json, os, sys, time
from urllib import request, error

def env_required(name: str) -> str:
    v = os.environ.get(name)
    if not v:
        print(f"missing env: {name}", file=sys.stderr)
        sys.exit(2)
    return v

def map_to_stream(entry: dict, device_id: str) -> tuple[dict, list]:
    """Convert one AuditEntry JSON into (labels, [[ns, line]]) for Loki."""
    # Labels: cardinality-bounded fields only (no user_id, no resource).
    labels = {
        "device_id": device_id,
        "category": str(entry.get("category", "audit")),
        "outcome": str(entry.get("outcome", entry.get("result", "unknown"))),
        "action": str(entry.get("action", "unknown"))[:32],
    }
    # Loki ns timestamp
    ts_s = float(entry.get("timestamp", time.time()))
    ns = str(int(ts_s * 1_000_000_000))
    line = json.dumps(entry, separators=(",", ":"))
    return labels, [[ns, line]]

def push(loki_url: str, tenant: str | None, auth: tuple[str, str] | None, batch: list[dict]) -> int:
    body = json.dumps({"streams": batch}).encode("utf-8")
    req = request.Request(loki_url, data=body, method="POST")
    req.add_header("Content-Type", "application/json")
    if tenant:
        req.add_header("X-Scope-OrgID", tenant)
    if auth:
        import base64
        token = base64.b64encode(f"{auth[0]}:{auth[1]}".encode()).decode()
        req.add_header("Authorization", f"Basic {token}")
    try:
        with request.urlopen(req, timeout=10) as r:
            return r.status
    except error.HTTPError as e:
        print(f"loki push HTTP {e.code}: {e.read()[:200]!r}", file=sys.stderr)
        return e.code
    except Exception as e:
        print(f"loki push failed: {e}", file=sys.stderr)
        return -1

def main() -> int:
    p = argparse.ArgumentParser()
    p.add_argument("source", nargs="?", default="-", help="JSONL file path or '-' for stdin")
    args = p.parse_args()

    loki_url = env_required("LOKI_URL")
    tenant = os.environ.get("LOKI_TENANT")
    user = os.environ.get("LOKI_USERNAME")
    pw = os.environ.get("LOKI_PASSWORD")
    auth = (user, pw) if user and pw else None
    device = env_required("DEVICE_ID")
    batch_size = int(os.environ.get("BATCH_SIZE", "500"))
    batch_interval = float(os.environ.get("BATCH_INTERVAL_S", "5"))

    src = sys.stdin if args.source == "-" else open(args.source, "r")
    streams: dict[str, dict] = {}
    last_flush = time.time()
    sent = 0

    def flush():
        nonlocal streams, last_flush, sent
        if not streams:
            return
        batch = [{"stream": s["labels"], "values": s["values"]} for s in streams.values()]
        rc = push(loki_url, tenant, auth, batch)
        if rc == 204 or rc == 200:
            sent += sum(len(s["values"]) for s in streams.values())
        streams = {}
        last_flush = time.time()

    try:
        for line in src:
            line = line.strip()
            if not line:
                continue
            try:
                entry = json.loads(line)
            except json.JSONDecodeError:
                continue
            labels, values = map_to_stream(entry, device)
            key = json.dumps(labels, sort_keys=True)
            streams.setdefault(key, {"labels": labels, "values": []})["values"].extend(values)
            total = sum(len(s["values"]) for s in streams.values())
            if total >= batch_size or (time.time() - last_flush) >= batch_interval:
                flush()
        flush()
    finally:
        if src is not sys.stdin:
            src.close()
    print(f"shipped: {sent} events", file=sys.stderr)
    return 0

if __name__ == "__main__":
    sys.exit(main())
