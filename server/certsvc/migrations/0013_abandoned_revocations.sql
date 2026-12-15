-- SOC 2 CC6.1 / CC7.4 (security reviews of 6d518694, final-fix review I-2,
-- m4, m5): diverged revocations, their exit, and structural terminal states.

-- 1. A revocation is "retry needed" only after an actual divergence: OpenBao
--    revoked at least one of its serials and the transaction then rolled
--    back (issuance::RevocationFailure::finish).  A failure of the first
--    OpenBao call, with nothing revoked, leaves an ordinary pending request.
--    The state is a column, not a scan of the audit chain (review m4);
--    openbao_revoked_serials accumulates every serial OpenBao is known to
--    have revoked for the request across failed attempts.
--    openbao_revoked_serials may be empty only for a row marked by the
--    backfill below whose failure rows could not be read.
ALTER TABLE requests
    ADD COLUMN retry_needed boolean NOT NULL DEFAULT false,
    ADD COLUMN openbao_revoked_serials text[] NOT NULL DEFAULT ARRAY[]::text[];

-- Backfill (security review of 53c317e9, finding 1): since 778eff3c a
-- partial failure wrote a certificate_revocation_failed audit row naming the
-- request (details.request_id, details.revoked_in_openbao), and the request
-- stayed pending.  Such a request keeps its retry-needed state across this
-- migration: marked when any of its failure rows lists a revoked serial,
-- with the union of those serials; marked conservatively, with no serial
-- list, when a failure row's list cannot be read (missing, not an array, or
-- holding non-strings).  A row whose every list reads as empty (nothing was
-- revoked) stays an ordinary pending request.  Done BEFORE the CHECK below.
WITH failures AS (
    SELECT a.tenant_id, a.details->>'request_id' AS request_id,
           a.details->'revoked_in_openbao' AS serials
    FROM audit a
    WHERE a.action = 'certificate_revocation_failed'
),
readable AS (
    SELECT tenant_id, request_id, serials,
           -- CASE, not AND: PostgreSQL does not define AND evaluation order,
           -- and jsonb_array_elements fails on a non-array.
           CASE WHEN jsonb_typeof(serials) = 'array' THEN NOT EXISTS (
               SELECT 1 FROM jsonb_array_elements(serials) element
               WHERE jsonb_typeof(element) <> 'string'
           ) ELSE false END AS ok
    FROM failures
),
marks AS (
    SELECT r.tenant_id, r.id,
           bool_or(NOT COALESCE(f.ok, false)) AS unreadable,
           COALESCE(
               array_agg(DISTINCT serial.value ORDER BY serial.value)
                   FILTER (WHERE serial.value IS NOT NULL),
               ARRAY[]::text[]
           ) AS serials
    FROM requests r
    JOIN readable f ON f.tenant_id = r.tenant_id AND f.request_id = r.id::text
    LEFT JOIN LATERAL jsonb_array_elements_text(
        CASE WHEN f.ok THEN f.serials ELSE '[]'::jsonb END
    ) AS serial(value) ON true
    WHERE r.status = 'pending' AND r.request_kind = 'revocation'
    GROUP BY r.tenant_id, r.id
)
UPDATE requests r
SET retry_needed = true, openbao_revoked_serials = m.serials
FROM marks m
WHERE r.tenant_id = m.tenant_id AND r.id = m.id
  AND (m.unreadable OR cardinality(m.serials) > 0);

ALTER TABLE requests
    ADD CONSTRAINT requests_retry_needed_shape_check CHECK (
        NOT retry_needed OR request_kind = 'revocation'
    );

-- 2. 'abandoned': a retry-needed revocation closed WITHOUT executing because
--    the retry cannot succeed.  Distinct from 'refused': OpenBao may have
--    revoked serials and certsvc was NOT reconciled (audit row
--    revocation_abandoned_unreconciled).  Only an approver other than the
--    requester, always with a written reason, and only a retry-needed row.
-- 3. Review m5: a withdrawal must name who withdrew (decided_by NOT NULL).
ALTER TABLE requests DROP CONSTRAINT requests_status_check;
ALTER TABLE requests DROP CONSTRAINT requests_refusal_shape_check;
ALTER TABLE requests
    ADD CONSTRAINT requests_status_check CHECK (
        status IN ('pending', 'approved', 'issued', 'refused', 'withdrawn', 'expired',
                   'abandoned')
    ),
    ADD CONSTRAINT requests_refusal_shape_check CHECK (
        (status <> 'refused'
            OR (decided_by IS NOT NULL AND decided_by <> requested_by
                AND refusal_reason IS NOT NULL))
        AND (status <> 'withdrawn'
            OR (decided_by IS NOT NULL AND decided_by = requested_by))
        AND (status <> 'expired' OR decided_by IS NULL)
        AND (status <> 'abandoned'
            OR (retry_needed AND decided_by IS NOT NULL AND decided_by <> requested_by
                AND refusal_reason IS NOT NULL))
    );

ALTER TABLE policy_requests DROP CONSTRAINT policy_requests_two_person_check;
ALTER TABLE policy_requests
    ADD CONSTRAINT policy_requests_two_person_check CHECK (
        (status NOT IN ('applied', 'refused')
            OR (decided_by IS NOT NULL AND decided_by <> requested_by))
        AND (status <> 'refused' OR refusal_reason IS NOT NULL)
        AND (status <> 'withdrawn'
            OR (decided_by IS NOT NULL AND decided_by = requested_by))
        AND (status <> 'expired' OR decided_by IS NULL)
    );

-- 4. Review m5: a row never leaves a terminal state.  "A refused, withdrawn,
--    expired or abandoned request never executes" no longer rests only on
--    the code's WHERE status = 'pending'.  The terminal states are the
--    trigger arguments.
CREATE FUNCTION certsvc_refuse_terminal_exit() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF OLD.status = ANY (TG_ARGV) AND NEW.status IS DISTINCT FROM OLD.status THEN
        RAISE EXCEPTION '% row % is %, a terminal state', TG_TABLE_NAME, OLD.id, OLD.status
            USING ERRCODE = 'check_violation';
    END IF;
    RETURN NEW;
END;
$$;

CREATE TRIGGER requests_terminal_guard
BEFORE UPDATE OF status ON requests
FOR EACH ROW EXECUTE FUNCTION certsvc_refuse_terminal_exit(
    'issued', 'refused', 'withdrawn', 'expired', 'abandoned');

CREATE TRIGGER policy_requests_terminal_guard
BEFORE UPDATE OF status ON policy_requests
FOR EACH ROW EXECUTE FUNCTION certsvc_refuse_terminal_exit(
    'applied', 'refused', 'withdrawn', 'expired');
