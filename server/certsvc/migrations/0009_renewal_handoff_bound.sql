-- SOC 2 CC6.1 / CC6.3, IEC 81001-5-1 (Plan D Task 4 review, 2026-11-26):
-- bound the renewal hand-off of migration 0008.
--
-- 0008 let a retired board certificate keep checking in while its direct
-- successor is issued and has never checked in, with no bound other than the
-- predecessor's own notAfter.  A successor that never checks in (board
-- offline for good, or the renewal was done to retire a credential the
-- operator no longer trusts) kept the old certificate authenticating for up
-- to its whole remaining validity.
--
-- handoff_expires_at: set on the PREDECESSOR when a board renewal retires it
-- (issuance::RENEWAL_HANDOFF_DAYS after the renewal, database clock).  The
-- hand-off is open only while now() < handoff_expires_at AND the successor
-- is issued and has never checked in.  NULL = no hand-off (every retirement
-- that is not a board renewal, and every row retired before 0008).
--
-- Revoking the predecessor or the successor closes the hand-off at once:
-- issuance now allows revoking a retired certificate (its status becomes
-- 'revoked'), and the hand-off requires the successor's status = 'issued'.
ALTER TABLE certificates ADD COLUMN handoff_expires_at timestamptz;

-- Hand-offs opened under 0008 (no bound yet) get the same bound, counted
-- from the successor's creation, i.e. the renewal time.  Already-closed or
-- non-renewal rows stay NULL.  '7 days' is RENEWAL_HANDOFF_DAYS as of this
-- migration (migrations are immutable; a later change of the constant
-- applies to new renewals only).
UPDATE certificates AS p
SET handoff_expires_at = s.created_at + interval '7 days'
FROM certificates AS s
WHERE s.tenant_id = p.tenant_id
  AND s.renewed_from_id = p.id
  AND s.kind = 'board'
  AND p.kind = 'board'
  AND p.status = 'retired'
  AND p.handoff_expires_at IS NULL;
