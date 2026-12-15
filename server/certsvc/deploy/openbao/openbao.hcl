# OpenBao server configuration of the hardened test stack
# (docker-compose.hardened.yml, scripts/test-hardened.sh; production gate
# "OpenBao hardening", UCF CR-008).  A non-dev server: sealed at start,
# initialised and unsealed explicitly, persistent integrated storage, TLS
# only.  Frameworks: SOC 2 CC6.1/CC6.7 (keys only behind an authenticated,
# encrypted channel), ISO 27001 A.8.24 (TLS 1.3 minimum).
#
# NOT a production configuration on its own: seal / KMS auto-unseal, HA (a
# multi-node raft cluster with retry_join), backups (raft snapshots) and the
# unseal-key custody are the operations runbook and UCF KEY-002.

# Integrated storage (raft), single node.  Persists in the
# `openbao-data` volume, which the image's entrypoint chowns to `openbao`.
storage "raft" {
  path    = "/openbao/file"
  node_id = "certsvc-hardened-test-1"
}

listener "tcp" {
  address         = "0.0.0.0:8200"
  cluster_address = "0.0.0.0:8201"
  # Throwaway server certificate signed by a throwaway CA, generated per
  # run by examples/gen_test_pki.rs into a temp directory (never committed).
  tls_cert_file   = "/openbao/tls/server.pem"
  tls_key_file    = "/openbao/tls/server-key.pem"
  tls_min_version = "tls13"
}

# Audit device (SOC 2 CC7.2, ISO 27001 A.8.15).  OpenBao 2.4 refuses
# `bao audit enable` over the API ("use declarative, config-based audit
# device management"), so the device is declared here and exists from the
# first request on.  Request and response secrets are HMAC'd by default.
audit "file" "certsvc-audit" {
  options {
    file_path = "/openbao/logs/audit.log"
  }
}

api_addr     = "https://openbao:8200"
cluster_addr = "https://openbao:8201"

# No browser UI: certsvc and operators use the API / `bao` CLI only.
ui = false

# mlock keeps memory pages with key material out of swap.  It is disabled
# because (1) OpenBao recommends it off with integrated storage: raft's
# BoltDB memory-maps its data file and mlock would pin the whole map, and
# (2) the container would otherwise need CAP_IPC_LOCK.  Production hosts
# instead run without swap (or with encrypted swap), per the runbook.
disable_mlock = true
