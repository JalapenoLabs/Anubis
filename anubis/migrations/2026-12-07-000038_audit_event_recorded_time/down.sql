ALTER TABLE audit_events
    ALTER COLUMN created_at SET DEFAULT now();
