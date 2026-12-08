-- Renames the framework's legal acceptances table to the name
-- 2026-12-07-000040_create_legal_records gives it, wherever it stands under
-- `legal_acceptances`, and touches nothing else.
--
-- `legal_acceptances` may be the framework's or the application's. A
-- deployment that ran 000040 while it created the table under that name holds
-- the framework's, and the code now reads `legal_document_acceptances`. An
-- application that kept consent records of its own before the framework did
-- may hold a table of the same name that has nothing to do with the
-- framework, holding the evidence it promised its users it keeps; renaming
-- that one would hand the framework rows it cannot read and take the
-- application's table away from it.
--
-- So the table is renamed only when it has the framework's shape: the three
-- columns that only the framework's table has (`email`, `document_version`,
-- `source`), and no `legal_document_acceptances` beside it. Anything else is
-- left exactly as it is. The index and the three constraints Postgres named
-- after the table are renamed with it, so a renamed table and one 000040
-- creates today read the same in `\d`.
DO $$
DECLARE
    suffix TEXT;
BEGIN
    IF to_regclass('legal_document_acceptances') IS NOT NULL THEN
        RETURN;
    END IF;

    IF (
        SELECT count(*)
        FROM information_schema.columns
        WHERE table_schema = current_schema()
          AND table_name = 'legal_acceptances'
          AND column_name IN ('email', 'document_version', 'source')
    ) < 3 THEN
        RETURN;
    END IF;

    ALTER TABLE legal_acceptances RENAME TO legal_document_acceptances;
    ALTER INDEX IF EXISTS legal_acceptances_user_document_idx
        RENAME TO legal_document_acceptances_user_document_idx;

    FOREACH suffix IN ARRAY ARRAY['pkey', 'user_id_fkey', 'source_check'] LOOP
        IF EXISTS (
            SELECT 1
            FROM pg_constraint
            WHERE conrelid = 'legal_document_acceptances'::regclass
              AND conname = 'legal_acceptances_' || suffix
        ) THEN
            EXECUTE format(
                'ALTER TABLE legal_document_acceptances RENAME CONSTRAINT %I TO %I',
                'legal_acceptances_' || suffix,
                'legal_document_acceptances_' || suffix
            );
        END IF;
    END LOOP;
END
$$;
