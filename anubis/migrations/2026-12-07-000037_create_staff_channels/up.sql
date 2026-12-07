-- Staff channels: Slack and Discord channels an operator points the
-- deployment's events at, each choosing its own events from none. See
-- `anubis::staff_channels` and `docs/staff-channels.md`.
--
-- A channel's address is itself a credential (anyone holding it can post to
-- the channel), so it is not kept here: it is sealed in `credentials` under
-- the name `STAFF_CHANNEL_<id>`, and this table keeps only the form it is
-- shown in, with the token segment hidden.
CREATE TABLE staff_channels (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    name TEXT NOT NULL CHECK (char_length(btrim(name)) BETWEEN 1 AND 100),
    kind TEXT NOT NULL CHECK (kind IN ('slack', 'discord')),
    shown_address TEXT NOT NULL,
    -- The event types it receives; empty receives nothing.
    event_types TEXT[] NOT NULL DEFAULT '{}'
        CHECK (array_position(event_types, NULL) IS NULL),
    -- A paused channel receives nothing new. `pause_reason` says why the
    -- framework paused it (an address the service refused, or one that kept
    -- failing), and is null when an operator paused it or it is live.
    active BOOLEAN NOT NULL DEFAULT true,
    pause_reason TEXT,
    -- Delivery's own state. Nothing is posted before `next_send_at`, which is
    -- how a channel is held to its service's rate limit and to a failure's
    -- backoff. `run_id` is the one delivery run under way, due at
    -- `run_due_at`, so deliveries to one channel never run side by side.
    next_send_at TIMESTAMPTZ,
    run_id UUID,
    run_due_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    -- Moved by an operator's edits alone, so no trigger: delivery writes this
    -- row's delivery columns every time it posts, and that is not an edit.
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT staff_channels_run_has_due CHECK ((run_id IS NULL) = (run_due_at IS NULL)),
    CONSTRAINT staff_channels_reason_only_when_paused CHECK (pause_reason IS NULL OR NOT active)
);

-- One event's journey to one channel. The payload is the event as it was
-- emitted, already redacted, and the message is rendered from it when it is
-- posted, so a test and a retry take the path the first attempt took.
CREATE TABLE staff_channel_deliveries (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    staff_channel_id UUID NOT NULL REFERENCES staff_channels (id) ON DELETE CASCADE,
    event_type TEXT NOT NULL,
    payload JSONB NOT NULL,
    -- `pending` waits its turn, `failed` waits for a retry, `sent` went alone,
    -- `folded` went inside a summary of a burst, `dead` will not be sent
    -- again, and `skipped` was dropped because its channel was paused.
    status TEXT NOT NULL DEFAULT 'pending'
        CHECK (status IN ('pending', 'failed', 'sent', 'folded', 'dead', 'skipped')),
    attempts INTEGER NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    response_status INTEGER,
    last_error TEXT,
    -- When the service accepted the message carrying it.
    sent_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT staff_channel_deliveries_sent_has_time
        CHECK ((status IN ('sent', 'folded')) = (sent_at IS NOT NULL))
);

CREATE TRIGGER set_updated_at BEFORE UPDATE ON staff_channel_deliveries
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();

-- The delivery log, newest first.
CREATE INDEX staff_channel_deliveries_log
    ON staff_channel_deliveries (staff_channel_id, created_at DESC);
-- What a channel still has to post, oldest first.
CREATE INDEX staff_channel_deliveries_waiting
    ON staff_channel_deliveries (staff_channel_id, created_at)
    WHERE status IN ('pending', 'failed');
-- When each kind of event last reached a channel, which is what folds a burst.
CREATE INDEX staff_channel_deliveries_last_sent
    ON staff_channel_deliveries (staff_channel_id, event_type, sent_at DESC)
    WHERE sent_at IS NOT NULL;

-- Every version of the application that has gone live, once each. A process
-- records the version it was built with as it boots, and only the boot that
-- records a version for the first time announces it, so instances booting
-- together announce it once and an old instance restarting mid-rollout
-- announces nothing.
CREATE TABLE releases (
    version TEXT PRIMARY KEY CHECK (char_length(btrim(version)) BETWEEN 1 AND 200),
    went_live_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
