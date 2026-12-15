-- SOC 2 CC6.1 / ISO 27001 A.8.5 (2026-11-26, TOTP replay): a TOTP code is
-- valid for its own 30 s step plus one step of skew either side, so a
-- captured code could open a second session for ~90 s.  Record the last
-- accepted time step per user; sign-in claims a strictly greater step with
-- one conditional UPDATE (src/auth.rs `claim_totp_step`).  NULL = no code
-- accepted yet.  Covered by the table-level certsvc_app grant from 0005.
ALTER TABLE users
    ADD COLUMN totp_last_step bigint
        CONSTRAINT users_totp_last_step_check CHECK (totp_last_step >= 0);
