-- SOC 2 CC6.1 / CC6.3 / CC7.4, IEC 81001-5-1 (Plan D Task 4 third review,
-- N1, 2026-11-26): a public key is banned from issuance and renewal ONLY
-- after a KEY-scope revocation.
--
-- 0010 refused any key that was on ANY revoked certificate.  A
-- certificate-scope revocation ("this certificate only", e.g. routine
-- cleanup of a retired predecessor whose hand-off is closed) then silently
-- made the surviving certificate on that key impossible to renew, so the
-- board failed at expiry, and the portal label said the opposite.  The ban
-- is now an explicit fact, written only when an approved revocation with
-- requests.revocation_scope = 'key' executes, in the same transaction as the
-- certificate rows it revokes and their audit rows.
--
-- Tenant-scoped: another tenant's bans say nothing about this tenant's keys.
-- key_digest = sha256(public_key_der) keeps the primary key small whatever
-- the key size; queries also compare the full bytes.  request_id names the
-- approved key-scope revocation that banned the key (the first one, when
-- several key-scope revocations hit one key: ON CONFLICT DO NOTHING).
-- Rows are never updated or deleted by the service: un-banning a key is not
-- a supported operation (re-enrol with a new key).
CREATE TABLE revoked_keys (
    tenant_id uuid NOT NULL REFERENCES tenants(id),
    key_digest bytea NOT NULL CHECK (octet_length(key_digest) = 32),
    public_key_der bytea NOT NULL CHECK (octet_length(public_key_der) > 0),
    request_id uuid NOT NULL,
    revoked_at timestamptz NOT NULL DEFAULT now(),
    CONSTRAINT revoked_keys_pk PRIMARY KEY (tenant_id, key_digest),
    CONSTRAINT revoked_keys_digest_check CHECK (key_digest = sha256(public_key_der)),
    CONSTRAINT revoked_keys_request_tenant_fk FOREIGN KEY (tenant_id, request_id)
        REFERENCES requests(tenant_id, id)
);

-- Backfill: key-scope revocations that already executed under 0010 banned
-- their key and still do.  Certificate-scope and pre-0010 (NULL scope)
-- revocations never asked for a ban, so their keys are NOT backfilled: a
-- surviving certificate on such a key becomes renewable again, which is
-- what "this certificate only" said.  requests.public_key_der of a
-- revocation row is the named certificate's key (issuance::request_revocation).
INSERT INTO revoked_keys (tenant_id, key_digest, public_key_der, request_id, revoked_at)
SELECT DISTINCT ON (r.tenant_id, sha256(r.public_key_der))
       r.tenant_id, sha256(r.public_key_der), r.public_key_der, r.id,
       COALESCE(r.decided_at, now())
FROM requests r
WHERE r.request_kind = 'revocation' AND r.revocation_scope = 'key'
  AND r.status = 'issued' AND r.public_key_der IS NOT NULL
ORDER BY r.tenant_id, sha256(r.public_key_der), r.decided_at NULLS LAST, r.id
ON CONFLICT DO NOTHING;

-- 0005: later migrations that add tables must GRANT to certsvc_app
-- explicitly.  No UPDATE/DELETE: a ban is permanent.
GRANT SELECT, INSERT ON revoked_keys TO certsvc_app;
