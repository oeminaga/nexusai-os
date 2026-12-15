-- Final whole-branch review I-2: the inviter relationship follows EVERY
-- accepted invite of an account, not only the current one, and the invite
-- rows it rests on are write-once (SOC 2 CC6.1 / CC6.3, ISO 27001 A.5.3
-- segregation of duties / A.5.18 access rights, HIPAA
-- 164.308(a)(3)(ii)(C) termination procedures, 164.308(a)(4) information
-- access management).  2026-11-27.
--
-- 1. user_invites.accepted_at: set once, in the same UPDATE that spends the
--    token, when users::accept_invite enrols the account with it.  Every
--    accepted invite's created_by held a set of the account's credentials
--    at some point, so users::inviter_related and
--    users::tenant_has_independent_pair take ALL of them as the account's
--    holders.  Following only users.enrolled_invite_id (0020) let an
--    ancestor be shed: an honest two-person reset re-parented the account,
--    and a reset cycle ended the walk, after which accounts one person
--    controlled read as independent.  Invites voided unused (another invite
--    of the account was accepted, or a reset superseded it) keep
--    accepted_at NULL: their holder never chose any credential.
--
--    Backfill: every invite some account is currently enrolled with
--    (users.enrolled_invite_id, 0020) was accepted, at its used_at.  Older
--    accepted invites (before 0020 nothing recorded which one enrolled the
--    account) cannot be told apart from voided ones and stay NULL; for
--    accounts enrolled before 0020 created_by was a console NULL or the
--    pre-0020 history the README already describes.
ALTER TABLE user_invites ADD COLUMN accepted_at timestamptz;

UPDATE user_invites i SET accepted_at = i.used_at
WHERE i.used_at IS NOT NULL
  AND EXISTS (SELECT 1 FROM users u WHERE u.enrolled_invite_id = i.id);

ALTER TABLE user_invites
    ADD CONSTRAINT user_invites_accepted_used_check
        CHECK (accepted_at IS NULL OR used_at IS NOT NULL);

-- The holder walks look up the accepted invites of each node.
CREATE INDEX user_invites_accepted_idx ON user_invites (user_id, created_by)
    WHERE accepted_at IS NOT NULL;

-- 2. Write-once invite rows (final review deferred minor of Task 5).  The
--    serving role keeps UPDATE on user_invites (it spends tokens), but only
--    that: id, user_id, token_hash, purpose, created_by, created_at and
--    expires_at never change after INSERT; used_at goes NULL -> a value
--    once and never back; accepted_at likewise, and only in the UPDATE that
--    sets used_at (an invite voided earlier is never "accepted" later).  A
--    compromised service can therefore not rewrite who held a token, hide
--    an acceptance, or re-open a spent invite.  Refused with SQLSTATE 42501
--    (insufficient_privilege) for every writer, the owner included: a
--    fixture that must move time (tests) disables the trigger as the owner.
CREATE FUNCTION user_invites_write_once() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.id IS DISTINCT FROM OLD.id
       OR NEW.user_id IS DISTINCT FROM OLD.user_id
       OR NEW.token_hash IS DISTINCT FROM OLD.token_hash
       OR NEW.purpose IS DISTINCT FROM OLD.purpose
       OR NEW.created_by IS DISTINCT FROM OLD.created_by
       OR NEW.created_at IS DISTINCT FROM OLD.created_at
       OR NEW.expires_at IS DISTINCT FROM OLD.expires_at THEN
        RAISE EXCEPTION 'user_invites row % is write-once', OLD.id
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF OLD.used_at IS NOT NULL AND NEW.used_at IS DISTINCT FROM OLD.used_at THEN
        RAISE EXCEPTION 'user_invites row % is already spent', OLD.id
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF OLD.accepted_at IS NOT NULL AND NEW.accepted_at IS DISTINCT FROM OLD.accepted_at THEN
        RAISE EXCEPTION 'user_invites row % is already accepted', OLD.id
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    IF OLD.accepted_at IS NULL AND NEW.accepted_at IS NOT NULL AND OLD.used_at IS NOT NULL THEN
        RAISE EXCEPTION 'user_invites row % was spent without being accepted', OLD.id
            USING ERRCODE = 'insufficient_privilege';
    END IF;
    RETURN NEW;
END;
$$;

REVOKE ALL ON FUNCTION user_invites_write_once() FROM PUBLIC;

CREATE TRIGGER user_invites_write_once
BEFORE UPDATE ON user_invites
FOR EACH ROW EXECUTE FUNCTION user_invites_write_once();
