-- Nothing to undo. The table this migration may rename ends under the name
-- 2026-12-07-000040_create_legal_records creates it with, so reverting that
-- migration drops it whichever way it got there; renaming it back here would
-- leave that revert nothing to drop. A statement rather than comments alone,
-- because a migration file with no statement in it is an empty query.
SELECT 1;
