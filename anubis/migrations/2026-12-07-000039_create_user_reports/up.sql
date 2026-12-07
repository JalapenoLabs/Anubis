-- Feedback and bug reports people write, one row each, and the issue each was
-- filed as.
--
-- Unlike `error_reports`, nothing here is deduplicated: two people writing
-- about one problem have told the team two things, so every report is its own
-- row and its own issue. See `anubis::reporting::user_reports`.
CREATE TABLE user_reports (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    -- `feedback` or `bug`, which is also the label its issue carries.
    kind TEXT NOT NULL CHECK (kind IN ('feedback', 'bug')),
    -- What they wrote, as they wrote it. The issue and the staff channels get a
    -- redacted copy; this is what a reply is written against.
    message TEXT NOT NULL CHECK (char_length(message) BETWEEN 1 AND 5000),
    -- Where it was sent from, as the browser said: the page's path, the
    -- build its bundle was stamped with, and the user agent.
    page TEXT,
    build TEXT,
    browser TEXT,
    -- The signed-in account that sent it, whose own address a reply goes to.
    -- A report outlives its account, as an audit row does.
    user_id UUID REFERENCES users (id) ON DELETE SET NULL,
    -- The address someone not signed in left for a reply. Never filed in the
    -- issue, and never set for a signed-in report.
    reply_email TEXT CHECK (char_length(reply_email) <= 320),
    -- Where it stands with the tracker.
    --
    -- `queued`: its filing job is in the queue, or ran out of attempts and sits
    -- in `dead_jobs`. `filed`: it is an issue. `failed`: the tracker refused.
    -- `unconfigured`: nothing is configured to file with.
    state TEXT NOT NULL DEFAULT 'queued'
        CHECK (state IN ('queued', 'filed', 'failed', 'unconfigured')),
    issue_number BIGINT,
    issue_url TEXT,
    -- Why it has no issue. Null once it has one.
    failure TEXT,
    -- Whether a create may have reached the tracker without its outcome being
    -- recorded here: set before the request goes out, so the next attempt
    -- searches for the report's id before creating. See `error_reports`.
    create_unconfirmed BOOLEAN NOT NULL DEFAULT false,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    filed_at TIMESTAMPTZ
);

-- What an operator's screen lists: the reports sent most recently.
CREATE INDEX user_reports_created_at ON user_reports (created_at DESC);

-- An account's own reports, and the `ON DELETE SET NULL` when it goes.
CREATE INDEX user_reports_user_id ON user_reports (user_id) WHERE user_id IS NOT NULL;
