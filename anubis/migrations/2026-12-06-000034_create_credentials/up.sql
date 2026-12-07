-- The deployment's credentials and settings, kept in the database so an
-- operator replaces one from a settings screen and every process uses it at
-- once, with no restart and no edit to the environment.
--
-- One row per name. A name is spelled the way an environment variable is
-- (`STRIPE_SECRET_KEY`), because the framework's own credentials are exactly
-- the variables they replace: a value still in the environment seeds the row
-- of the same name once, the first time the store meets it. See
-- `anubis::credentials` and `docs/credentials.md`.
--
-- A secret is sealed with `anubis::auth::secret_box` under ANUBIS_SECRET_KEY
-- and is never handed back once stored: it is replaced, not read. A setting
-- that is not secret (a sender address, a client id) is stored as written.
-- Which a name is, and whether a setting is served to browsers, is its
-- declaration's to say, in the application's code, never a column here: a
-- stored flag could outlive a declaration that changed, and serve a value
-- that has since become a secret.
CREATE TABLE credentials (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    name TEXT NOT NULL UNIQUE CHECK (name ~ '^[A-Z][A-Z0-9_]{0,127}$'),
    -- At most one of the two holds the value, and neither once it is cleared.
    -- A cleared row stays, so a variable left in the environment never brings
    -- a credential an operator deleted back to life on the next boot.
    sealed_value TEXT,
    plain_value TEXT,
    -- When the provider stops accepting it, typed in by an operator or read
    -- from the provider itself (GitHub says so on every response).
    expires_at TIMESTAMPTZ,
    expiry_source TEXT CHECK (expiry_source IN ('typed', 'provider')),
    -- The nearest warning already sent for this expiry, in days before it: 14,
    -- then 7, then 1. Cleared whenever the expiry moves, so a renewed
    -- credential is warned about again before its new date.
    warned_days_before_expiry INTEGER CHECK (warned_days_before_expiry > 0),
    -- The last time anything asked the provider about the value, and the last
    -- time the provider accepted it.
    checked_at TIMESTAMPTZ,
    verified_at TIMESTAMPTZ,
    -- When the provider first refused the current value, and its words the
    -- last time it did. Both clear the moment it is accepted again, so the
    -- first refusal is the one operators are warned about.
    refused_at TIMESTAMPTZ,
    refusal TEXT,
    -- Whether a refusal was met using the value rather than checking it. A
    -- check proves only what it asks (a GitHub check reads the repository; a
    -- filing writes issues), so a check that passes never clears a refusal
    -- met in use: only a use that works, or a new value, does.
    refused_in_use BOOLEAN NOT NULL DEFAULT false,
    -- When the value was last written, and by whom: null for the system (the
    -- environment seed, a rotation) and for an account since deleted.
    value_set_at TIMESTAMPTZ,
    value_set_by UUID REFERENCES users (id) ON DELETE SET NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT credentials_one_value CHECK (sealed_value IS NULL OR plain_value IS NULL),
    CONSTRAINT credentials_expiry_has_source CHECK ((expires_at IS NULL) = (expiry_source IS NULL)),
    CONSTRAINT credentials_refusal_has_words CHECK ((refused_at IS NULL) = (refusal IS NULL))
);

CREATE TRIGGER set_updated_at BEFORE UPDATE ON credentials
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();

-- Every process keeps the values in memory and listens on this channel, so a
-- value written by anyone (the settings screen, `anubis secret rotate`, an
-- operator at a psql prompt) reaches every process when its transaction
-- commits. A trigger rather than a call in the writing code is what makes
-- "anyone" true. Only the columns a reader uses notify: the bookkeeping a
-- check writes moves nothing a process holds.
CREATE FUNCTION notify_credentials_changed() RETURNS trigger AS $$
BEGIN
    PERFORM pg_notify('anubis_credentials', COALESCE(NEW.name, OLD.name));
    RETURN NULL;
END;
$$ LANGUAGE plpgsql;

CREATE TRIGGER notify_credentials_changed
    AFTER INSERT OR DELETE OR UPDATE OF name, sealed_value, plain_value ON credentials
    FOR EACH ROW EXECUTE FUNCTION notify_credentials_changed();

-- The daily check's expiry sweep reads only the rows that expire.
CREATE INDEX credentials_expires_at ON credentials (expires_at) WHERE expires_at IS NOT NULL;
