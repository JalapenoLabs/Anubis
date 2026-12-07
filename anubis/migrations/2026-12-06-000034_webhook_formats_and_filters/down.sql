DROP INDEX webhook_endpoints_resource_idx;

-- Two kinds of endpoint cannot survive the columns that made them what they
-- are. A chat endpoint's sealed credential is its address, which a JSON
-- endpoint would read as a signing secret. A filtered endpoint would lose its
-- filter and start receiving every event of its team, which is more than
-- anyone subscribed it to.
DELETE FROM webhook_endpoints WHERE format <> 'json' OR resource_kind IS NOT NULL;

COMMENT ON COLUMN webhook_endpoints.secret IS NULL;

ALTER TABLE webhook_endpoints
    DROP CONSTRAINT webhook_endpoints_resource_whole,
    DROP COLUMN resource_id,
    DROP COLUMN resource_kind,
    DROP COLUMN format;
