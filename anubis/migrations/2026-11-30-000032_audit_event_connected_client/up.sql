-- The connected client an act was made through, when an MCP tool ran one of
-- the application's own routes for the person its client acts for.
--
-- Copied from the client's name as the person saw it at consent, for the same
-- reason `actor_name` is: the log has to say "Claude Code did this as Ada"
-- long after the grant behind it was revoked. Nullable, because almost every
-- act is made by a person in a browser, a job, or a token that is not a
-- connected client's.
ALTER TABLE audit_events
    ADD COLUMN connected_client TEXT;
