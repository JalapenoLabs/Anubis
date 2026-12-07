-- Outgoing webhooks gain a format and a resource filter.
--
-- A format says what a delivery's body is: the signed JSON every endpoint
-- received until now, or a message a Discord or Slack channel renders. The
-- filter narrows an endpoint to one of the application's records, so a server's
-- endpoint hears that server's events and no other's.
ALTER TABLE webhook_endpoints
    -- `json` is signed with the endpoint's secret; `discord` and `slack` are
    -- posted unsigned, because neither service verifies a signature.
    ADD COLUMN format TEXT NOT NULL DEFAULT 'json'
        CHECK (format IN ('json', 'discord', 'slack')),
    -- The record the endpoint is about, spelled the way resource grants spell
    -- a kind. The records are the application's, in tables the framework cannot
    -- see, so `resource_id` is never a foreign key: an endpoint naming a record
    -- that no longer exists is inert, and `anubis::webhooks::forget_resource`
    -- removes it.
    ADD COLUMN resource_kind TEXT
        CHECK (resource_kind ~ '^[A-Za-z][A-Za-z0-9_]{0,63}$'),
    ADD COLUMN resource_id UUID,
    -- A kind with no id, or an id with no kind, filters on nothing anyone can
    -- emit, so the two are set together or not at all.
    ADD CONSTRAINT webhook_endpoints_resource_whole
        CHECK ((resource_kind IS NULL) = (resource_id IS NULL));

-- `secret` now holds the credential a delivery needs, sealed either way: the
-- signing secret of a `json` endpoint, or the whole address of a `discord` or
-- `slack` one, since a chat webhook's address is itself the credential that
-- lets anyone holding it post to the channel. `url` keeps what is shown, which
-- for a chat endpoint is that address with its secret segment hidden.
COMMENT ON COLUMN webhook_endpoints.secret IS
    'Sealed with secret_box: the signing secret (json) or the full address (discord, slack)';

-- Forgetting a deleted record's endpoints reads by kind and id, which the team
-- index cannot serve without its leading column.
CREATE INDEX webhook_endpoints_resource_idx
    ON webhook_endpoints (resource_kind, resource_id)
    WHERE resource_kind IS NOT NULL;
