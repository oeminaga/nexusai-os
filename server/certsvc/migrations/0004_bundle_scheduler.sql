-- SOC 2 CC7.2 / CC8.1: sequence allocation, retryable rebuild work and
-- reminder deduplication commit atomically with their originating changes.
CREATE TABLE bundle_groups (
    tenant_id uuid NOT NULL REFERENCES tenants(id),
    group_id uuid NOT NULL,
    next_seq bigint NOT NULL DEFAULT 1 CHECK (next_seq > 0),
    dirty boolean NOT NULL DEFAULT true,
    last_error text,
    -- Retry backoff (re-review R2-1, 2026-11-26): a failed build is retried
    -- no earlier than next_attempt_at, so permanently failing groups cannot
    -- occupy every scheduler tick.  '-infinity' = due now; reset by a
    -- successful build and by every new enqueue (new input, new attempt).
    failure_count integer NOT NULL DEFAULT 0 CHECK (failure_count >= 0),
    next_attempt_at timestamptz NOT NULL DEFAULT '-infinity',
    updated_at timestamptz NOT NULL DEFAULT now(),
    CONSTRAINT bundle_groups_tenant_group_pk PRIMARY KEY (tenant_id, group_id)
);

WITH existing_groups AS (
    SELECT id AS tenant_id, id AS group_id FROM tenants
    UNION
    SELECT tenant_id, group_id FROM boards
    UNION
    SELECT tenant_id, group_id FROM certificates
    UNION
    SELECT tenant_id, group_id FROM bundles
), bundle_history AS (
    SELECT tenant_id, group_id, max(seq) AS max_seq
    FROM bundles
    GROUP BY tenant_id, group_id
)
INSERT INTO bundle_groups (tenant_id, group_id, next_seq, dirty)
SELECT groups.tenant_id, groups.group_id,
       COALESCE(history.max_seq, 0) + 1,
       history.max_seq IS NULL
FROM existing_groups groups
LEFT JOIN bundle_history history
    ON history.tenant_id = groups.tenant_id AND history.group_id = groups.group_id
ON CONFLICT (tenant_id, group_id) DO UPDATE
SET next_seq = GREATEST(bundle_groups.next_seq, EXCLUDED.next_seq),
    dirty = bundle_groups.dirty OR EXCLUDED.dirty;

CREATE INDEX bundle_groups_dirty_idx ON bundle_groups (next_attempt_at, tenant_id, group_id)
    WHERE dirty;

CREATE TABLE renewal_reminders (
    tenant_id uuid NOT NULL,
    certificate_id uuid NOT NULL,
    certificate_not_after timestamptz NOT NULL,
    reminded_at timestamptz NOT NULL DEFAULT now(),
    CONSTRAINT renewal_reminders_tenant_certificate_pk PRIMARY KEY (tenant_id, certificate_id),
    CONSTRAINT renewal_reminders_certificate_tenant_fk FOREIGN KEY (tenant_id, certificate_id)
        REFERENCES certificates(tenant_id, id)
);

CREATE INDEX renewal_reminders_time_idx ON renewal_reminders (tenant_id, reminded_at);

-- New rows must be encodable by NXCB. Legacy violations stay quarantined
-- rather than failing the upgrade or being rewritten into a different identity.
UPDATE boards
SET is_active = false, updated_at = now()
WHERE NOT (
    octet_length(board_serial) BETWEEN 1 AND 32
    AND board_serial ~ '^[ -~]+$'
);

ALTER TABLE boards
    ADD CONSTRAINT boards_nxcb_serial_check
    CHECK (
        octet_length(board_serial) BETWEEN 1 AND 32
        AND board_serial ~ '^[ -~]+$'
    ) NOT VALID;
