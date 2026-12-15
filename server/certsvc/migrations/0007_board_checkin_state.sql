-- SOC 2 CC7.2 / ISO 27001 A.8.15 (Plan D Task 4, 2026-11-26): board
-- check-ins are audited per OUTCOME CHANGE, not per poll.  A board polls every
-- 6 h and nearly always gets 204; one audit row per poll would bury every
-- other event in the tenant's chain.  This table holds the last outcome that
-- was audited for each board; `board_api` compares the new outcome with it
-- and, only when it differs, updates it and appends the audit row in ONE
-- transaction, so the stored state never claims an outcome the chain lacks.
--
-- A separate table rather than columns on `boards`: the NXCB serial CHECK
-- from 0004 is NOT VALID, so any UPDATE of a quarantined legacy board row is
-- re-checked and refused; check-in bookkeeping must not depend on (or be able
-- to alter) the board row an administrator manages.
--
-- last_outcome: NULL = never checked in (the next outcome is "first_seen");
-- otherwise 'ok:<seq>' (200/204, the board holds <seq>), 'no_bundle' (404) or
-- 'refused:<reason>' (403 for an authenticated board).
CREATE TABLE board_checkin_state (
    tenant_id uuid NOT NULL,
    board_id uuid NOT NULL,
    last_outcome text CHECK (last_outcome IS NULL OR length(last_outcome) BETWEEN 1 AND 64),
    updated_at timestamptz NOT NULL DEFAULT now(),
    CONSTRAINT board_checkin_state_pk PRIMARY KEY (tenant_id, board_id),
    CONSTRAINT board_checkin_state_board_tenant_fk FOREIGN KEY (tenant_id, board_id)
        REFERENCES boards(tenant_id, id)
);

-- 0005: later migrations that add tables must GRANT to certsvc_app explicitly.
GRANT SELECT, INSERT, UPDATE, DELETE ON board_checkin_state TO certsvc_app;
