-- Long-running MCP tool calls a connected client polls: the Tasks extension.
--
-- A task outlives the request that started it and is read from any instance,
-- so it is a row rather than anything held in memory. It belongs to the grant
-- whose token started it, which is the authorization context the extension
-- binds a task to: another connection reads it as a task that does not exist,
-- and the row goes with its grant.
--
-- `result` is the tool's result as the client reads it once the task
-- completed, which a check constraint holds to the status. `expires_at` is
-- when the task stops being answered and becomes the sweep's.
CREATE TABLE mcp_tasks (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    grant_id UUID NOT NULL REFERENCES oauth_grants (id) ON DELETE CASCADE,
    tool TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'working'
        CHECK (status IN ('working', 'completed', 'failed', 'cancelled')),
    status_message TEXT,
    result JSONB,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    expires_at TIMESTAMPTZ NOT NULL,
    CONSTRAINT mcp_tasks_result_when_completed
        CHECK ((status = 'completed') = (result IS NOT NULL))
);

CREATE INDEX mcp_tasks_grant_id ON mcp_tasks (grant_id);
CREATE INDEX mcp_tasks_expires_at ON mcp_tasks (expires_at);
