-- The last time step an authenticator's code was accepted at, so a code
-- already used is never accepted again.
--
-- A time-based code stays valid for its whole window, about ninety seconds
-- with the one step of clock skew either side that verification allows, so
-- without this a code read over a shoulder or out of a phishing page signs in
-- again until it expires. A code is accepted only at a step later than this
-- one, which is recorded in the transaction that accepts it. Null until the
-- enrollment's first code is accepted, and cleared when it is set up again
-- with a new secret.
ALTER TABLE user_mfa
    ADD COLUMN last_used_step BIGINT;
