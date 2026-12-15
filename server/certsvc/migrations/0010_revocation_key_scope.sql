-- SOC 2 CC6.1 / CC6.3 / CC7.4, IEC 81001-5-1 (Plan D Task 4 second review,
-- 2026-11-26): revocation covers every certificate that carries a key.
--
-- Renewal re-signs the SAME public key (issuance::request_renewal reuses the
-- stored CSR).  It is not a key rotation and never removes trust in a key.
-- Revoking one certificate of a renewed pair leaves the same key live in the
-- other one.  For a suspect key the operator must revoke EVERY certificate
-- that carries that public key and re-enrol the board or workstation with a
-- NEW key.  Revoking only a retired predecessor merely ends its hand-off.
--
-- Correction to the comments of migration 0009 (applied migrations are
-- checksummed by sqlx and must never be edited, so the correction lives
-- here):
--   * 0009 says a hand-off bound protects an operator who renewed "to retire
--     a credential the operator no longer trusts" and that revoking the
--     predecessor closes it.  Revoking the predecessor does close the
--     hand-off, but it does NOT deal with a distrusted key: the successor
--     carries the same key.  See above.
--   * 0009 says "Already-closed or non-renewal rows stay NULL".  Its UPDATE
--     has no filter on the successor's state, so retired predecessors whose
--     hand-off was already closed (successor checked in, revoked or retired)
--     also received a bound.  That is harmless: the hand-off additionally
--     requires an issued, never-checked-in successor, and none of those
--     states can return to that.  Non-renewal rows do stay NULL
--     (renewed_from_id is set only by renewals).

-- requests.revocation_scope: what an approved revocation revokes.
--   'key'         = the named certificate and every other certificate in the
--                   tenant with the same public_key_der that is not already
--                   revoked (issued or retired), in one approved action, one
--                   audit row per certificate.  The portal and API default.
--   'certificate' = the named certificate only.  The outcome and its audit
--                   row name any certificate on the same key that is still
--                   live.
-- NULL on revocation rows filed before this migration, executed as
-- 'certificate' (what was asked for at the time).  NULL on every
-- issue/renewal row.
ALTER TABLE requests
    ADD COLUMN revocation_scope text
        CHECK (revocation_scope IS NULL OR revocation_scope IN ('certificate', 'key')),
    ADD CONSTRAINT requests_revocation_scope_shape_check
        CHECK (revocation_scope IS NULL OR request_kind = 'revocation');

-- Key lookups (sibling certificates of a key, and the refusal to issue or
-- renew a key that is on a revoked certificate).  The digest keeps the index
-- entry small whatever the key size; queries compare the full bytes too.
CREATE INDEX certificates_tenant_key_idx
    ON certificates (tenant_id, sha256(public_key_der));

-- The renewal hand-off EXISTS (board_api::map_board_identity, the portal's
-- "hand-off open until" and the renewal refusal) finds a certificate's
-- direct successor by renewed_from_id (review M6).
CREATE INDEX certificates_tenant_renewed_from_idx
    ON certificates (tenant_id, renewed_from_id)
    WHERE renewed_from_id IS NOT NULL;
