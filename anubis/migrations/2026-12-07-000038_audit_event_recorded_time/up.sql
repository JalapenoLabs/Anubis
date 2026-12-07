-- An event's `created_at` is the moment its row is written, which is the
-- order the log reads in.
--
-- `now()` is the moment the recording transaction began, not when it acted. A
-- request that queues behind a lock (the organization row every tenancy
-- change takes first) has begun before the request ahead of it commits, so
-- under `now()` its event reads as the earlier of the two although it took
-- effect last, and two events written in one transaction tie.
-- `clock_timestamp()` is read as the row is inserted: an act a lock ordered
-- after another is written after that one committed, so it reads after it,
-- and events written in one transaction read in the order they were written.
ALTER TABLE audit_events
    ALTER COLUMN created_at SET DEFAULT clock_timestamp();
