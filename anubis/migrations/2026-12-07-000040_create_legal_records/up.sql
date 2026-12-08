-- The record of who accepted which version of which legal document, and of
-- every cookie consent decision tied to an account. See docs/legal.md.
--
-- Both tables are append-only: nothing in the framework updates or deletes a
-- row, so there is no `updated_at`. A deleted account nulls `user_id` and
-- leaves the copied `email` standing, exactly as the audit log keeps
-- `actor_name`, because the evidence is most needed after the relationship
-- has ended.
--
-- `accepted_at` and `decided_at` are the browser's clock, the moment the person
-- acted. `created_at` is the database's own, read as the row is written.
--
-- The acceptances table is `legal_document_acceptances`, not the shorter
-- `legal_acceptances`: an application that recorded consent before the
-- framework did is likely to own that name already, and a framework table
-- created under it would stop the application's boot.
-- 2026-12-08-000042_rename_legal_acceptances renames a `legal_acceptances` of
-- this table's shape to it, and leaves a table of any other shape alone.

CREATE TABLE legal_document_acceptances (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    user_id UUID REFERENCES users(id) ON DELETE SET NULL,
    email TEXT NOT NULL,
    document TEXT NOT NULL,
    document_version TIMESTAMPTZ NOT NULL,
    source TEXT NOT NULL CHECK (source IN ('sign_up', 'prompt')),
    accepted_at TIMESTAMPTZ NOT NULL,
    ip_address TEXT,
    user_agent TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp()
);

CREATE INDEX legal_document_acceptances_user_document_idx
    ON legal_document_acceptances (user_id, document, document_version);

CREATE TABLE cookie_consents (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    user_id UUID REFERENCES users(id) ON DELETE SET NULL,
    email TEXT NOT NULL,
    decision TEXT NOT NULL CHECK (decision IN ('accept_all', 'reject_all', 'custom')),
    categories JSONB NOT NULL,
    policy_version TIMESTAMPTZ NOT NULL,
    decided_at TIMESTAMPTZ NOT NULL,
    ip_address TEXT,
    user_agent TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp()
);

CREATE INDEX cookie_consents_user_idx ON cookie_consents (user_id, created_at DESC);

-- The newest version of each document the account accepted, keyed by document.
-- The gate reads it on every authenticated request through the session lookup
-- that already loads the user row, so asking "is anything pending" costs no
-- query. The rows above stay the evidence; this is only the answer.
ALTER TABLE users
    ADD COLUMN accepted_legal_versions JSONB NOT NULL DEFAULT '{}'::jsonb;
