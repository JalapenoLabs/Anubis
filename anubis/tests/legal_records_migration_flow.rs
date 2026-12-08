//! The rename of the framework's legal acceptances table, run over both
//! tables a deployment may already hold under `legal_acceptances`.
//!
//! Migration `000040` creates `legal_document_acceptances`. Before it reaches
//! a deployment, that deployment may hold a `legal_acceptances` of the
//! framework's own shape, from running `000040` while it created the table
//! under that name, or one of the application's, which kept consent records
//! of its own before the framework did. Migration `000042` renames the first,
//! with its rows, its index and its constraints, and must leave the second
//! exactly as it was: those rows are the evidence the application promised its
//! users it keeps, and the framework cannot read them.
//!
//! Requires `DATABASE_URL`; without it the tests log a skip and pass. CI
//! always provides one.

mod support;

use diesel::migration::{Migration, MigrationConnection, MigrationSource};
use diesel::pg::Pg;
use diesel::prelude::*;
use diesel::sql_types::Text;
use diesel_async::async_connection_wrapper::AsyncConnectionWrapper;
use diesel_async::{AsyncPgConnection, RunQueryDsl, SimpleAsyncConnection};
use diesel_migrations::MigrationHarness;

use support::TestDatabase;

/// The suffix of the migration that creates the legal records, matched by
/// name so that renumbering it never breaks this suite.
const CREATE_LEGAL_RECORDS: &str = "_create_legal_records";

/// The suffix of the migration under test.
const RENAME: &str = "_rename_legal_acceptances";

/// The framework's acceptances table as `000040` created it under the shorter
/// name, column for column, constraint for constraint, so a deployment that
/// ran it can be stood up without its migration file.
const FRAMEWORK_TABLE_UNDER_THE_SHORTER_NAME: &str = "
    CREATE TABLE legal_acceptances (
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
    CREATE INDEX legal_acceptances_user_document_idx
        ON legal_acceptances (user_id, document, document_version);
";

/// An application's own consent table under the same name, shaped the way an
/// application that kept one before the framework did keeps it: a version it
/// spells itself, an `updated_at`, and a unique index of its own.
const APPLICATION_TABLE: &str = "
    CREATE TABLE legal_acceptances (
        id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
        account_id UUID NOT NULL,
        document TEXT NOT NULL CHECK (length(btrim(document)) > 0),
        version TEXT NOT NULL CHECK (length(btrim(version)) > 0),
        accepted_at TIMESTAMPTZ NOT NULL DEFAULT now(),
        created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
        updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
    );
    CREATE UNIQUE INDEX legal_acceptances_account_document_version
        ON legal_acceptances (account_id, document, version);
    INSERT INTO legal_acceptances (id, account_id, document, version, accepted_at) VALUES
        ('7d0f2c55-0f4a-4f4e-9a7e-2f6f2b9a0c01', '0b3c3e7e-5d1d-4e7b-8c0a-6a4f6a1e2d01',
         'terms', '2026-12-07.1', '2026-12-07 21:05:00+00'),
        ('7d0f2c55-0f4a-4f4e-9a7e-2f6f2b9a0c02', '0b3c3e7e-5d1d-4e7b-8c0a-6a4f6a1e2d01',
         'privacy', '2026-12-07.1', '2026-12-07 21:05:01+00');
";

#[tokio::test]
async fn a_framework_table_under_the_shorter_name_is_renamed_with_its_rows() {
    let Some(database) = TestDatabase::create_bare("legal_records_migration_flow_rename").await
    else {
        return;
    };
    apply_before(database.url(), RENAME).await;
    let pool = database.pool().await;
    let mut connection = pool.get().await.expect("a connection");

    // What a deployment holds after running `000040` while it created the
    // table under `legal_acceptances`: that table, holding evidence, and no
    // other.
    connection
        .batch_execute(&format!(
            "DROP TABLE legal_document_acceptances; {FRAMEWORK_TABLE_UNDER_THE_SHORTER_NAME}
             INSERT INTO legal_acceptances
                 (email, document, document_version, source, accepted_at)
             VALUES
                 ('ada@example.com', 'terms_and_conditions', '2026-12-07 21:05:00+00',
                  'sign_up', '2026-12-08 09:00:00+00')"
        ))
        .await
        .expect("the shorter-named table must stand up");
    let rows_before = rows(&mut connection, "legal_acceptances").await;

    anubis::db::run_pending_migrations(database.url())
        .await
        .expect("the rename must apply over the framework's table");

    assert_eq!(
        exists(&mut connection, "legal_acceptances").await,
        "",
        "nothing is left under the shorter name",
    );
    assert_eq!(
        rows(&mut connection, "legal_document_acceptances").await,
        rows_before,
        "every row moves with the table, unchanged",
    );

    // A renamed table and one `000040` creates today read the same: its
    // columns, its index and its constraints carry the new name.
    let Some(fresh) = TestDatabase::create("legal_records_migration_flow_fresh").await else {
        return;
    };
    let fresh_pool = fresh.pool().await;
    let mut fresh_connection = fresh_pool.get().await.expect("a connection");
    assert_eq!(
        shape(&mut connection, "legal_document_acceptances").await,
        shape(&mut fresh_connection, "legal_document_acceptances").await,
    );
}

#[tokio::test]
async fn an_applications_own_table_under_that_name_is_left_exactly_as_it_was() {
    let Some(database) = TestDatabase::create_bare("legal_records_migration_flow_own").await else {
        return;
    };
    apply_before(database.url(), CREATE_LEGAL_RECORDS).await;
    let pool = database.pool().await;
    let mut connection = pool.get().await.expect("a connection");

    // The application's table exists before the framework's legal records
    // do, as it does on a deployment that recorded consent first.
    connection
        .batch_execute(APPLICATION_TABLE)
        .await
        .expect("the application's table must stand up");
    let rows_before = rows(&mut connection, "legal_acceptances").await;
    let shape_before = shape(&mut connection, "legal_acceptances").await;

    anubis::db::run_pending_migrations(database.url())
        .await
        .expect("the framework's legal records must apply beside the application's table");

    assert_eq!(
        rows(&mut connection, "legal_acceptances").await,
        rows_before,
        "the application's rows are untouched",
    );
    assert_eq!(
        shape(&mut connection, "legal_acceptances").await,
        shape_before,
        "the application's table keeps its columns, index and constraints",
    );
    assert_eq!(
        exists(&mut connection, "legal_document_acceptances").await,
        "legal_document_acceptances",
        "the framework's table stands beside it",
    );
    assert_eq!(
        rows(&mut connection, "legal_document_acceptances").await,
        "",
        "and holds nothing of the application's",
    );
}

/// The shape guard on its own. With nothing under the framework's name to
/// stop the rename, a `legal_acceptances` is still renamed only when it has
/// all three of the framework's own columns: the application's table has none
/// of them, and a table with two of them is still not the framework's.
#[tokio::test]
async fn only_a_table_with_all_three_framework_columns_is_renamed() {
    let partial = "
        CREATE TABLE legal_acceptances (
            id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
            email TEXT NOT NULL,
            source TEXT NOT NULL,
            accepted_at TIMESTAMPTZ NOT NULL DEFAULT now()
        );
        INSERT INTO legal_acceptances (email, source) VALUES ('ada@example.com', 'form');
    ";

    for (narrative, table) in [
        ("legal_records_migration_flow_guard_own", APPLICATION_TABLE),
        ("legal_records_migration_flow_guard_partial", partial),
    ] {
        let Some(database) = TestDatabase::create_bare(narrative).await else {
            return;
        };
        apply_before(database.url(), RENAME).await;
        let pool = database.pool().await;
        let mut connection = pool.get().await.expect("a connection");
        connection
            .batch_execute(&format!("DROP TABLE legal_document_acceptances; {table}"))
            .await
            .expect("the table must stand up in the framework's table's place");
        let rows_before = rows(&mut connection, "legal_acceptances").await;
        let shape_before = shape(&mut connection, "legal_acceptances").await;

        anubis::db::run_pending_migrations(database.url())
            .await
            .expect("the rename must apply, renaming nothing");

        assert_eq!(
            exists(&mut connection, "legal_document_acceptances").await,
            "",
            "{narrative}: nothing was renamed",
        );
        assert_eq!(
            rows(&mut connection, "legal_acceptances").await,
            rows_before,
            "{narrative}: the rows are untouched",
        );
        assert_eq!(
            shape(&mut connection, "legal_acceptances").await,
            shape_before,
            "{narrative}: the table keeps its columns, index and constraints",
        );
    }
}

/// Applies the framework's migrations in order, up to and not including the
/// one whose name ends with `suffix`.
async fn apply_before(url: &str, suffix: &'static str) {
    let url = url.to_owned();
    tokio::task::spawn_blocking(move || {
        let mut connection = AsyncConnectionWrapper::<AsyncPgConnection>::establish(&url)
            .expect("the migration connection must open");
        let mut migrations: Vec<Box<dyn Migration<Pg>>> =
            MigrationSource::<Pg>::migrations(&anubis::db::MIGRATIONS)
                .expect("the embedded migrations must list");
        migrations.sort_by(|left, right| left.name().version().cmp(&right.name().version()));
        // Applying one migration at a time skips the bookkeeping table a full
        // pass creates first, so it is created here.
        MigrationConnection::setup(&mut connection)
            .expect("the migration bookkeeping table must be creatable");

        let mut reached = false;
        for migration in &migrations {
            if migration.name().to_string().ends_with(suffix) {
                reached = true;
                break;
            }
            connection
                .run_migration(migration.as_ref())
                .expect("an earlier migration must apply");
        }
        assert!(reached, "a migration ending {suffix} must exist");
    })
    .await
    .expect("the migration task must not panic");
}

/// One text value a query answers.
#[derive(QueryableByName)]
struct Answer {
    #[diesel(sql_type = Text)]
    value: String,
}

/// Runs `query` with `table` bound as `$1`, answering its one text value.
async fn answer(connection: &mut AsyncPgConnection, query: &str, table: &str) -> String {
    diesel::sql_query(query)
        .bind::<Text, _>(table)
        .get_result::<Answer>(connection)
        .await
        .unwrap_or_else(|error| panic!("{error}: {query}"))
        .value
}

/// The table's name when it exists, or an empty string.
async fn exists(connection: &mut AsyncPgConnection, table: &str) -> String {
    answer(
        connection,
        "SELECT coalesce(to_regclass($1)::text, '') AS value",
        table,
    )
    .await
}

/// Every row of `table`, rendered whole and in id order, so two renderings
/// are equal exactly when the rows are.
async fn rows(connection: &mut AsyncPgConnection, table: &str) -> String {
    let query = format!(
        "SELECT coalesce(string_agg(row_to_json(t)::text, E'\\n' ORDER BY t.id), '') AS value \
         FROM {table} t"
    );
    diesel::sql_query(&query)
        .get_result::<Answer>(connection)
        .await
        .unwrap_or_else(|error| panic!("{error}: {query}"))
        .value
}

/// The table's columns, indexes and constraints, by name and definition.
async fn shape(connection: &mut AsyncPgConnection, table: &str) -> String {
    let columns = answer(
        connection,
        "SELECT string_agg(\
             column_name || ' ' || data_type || ' ' || is_nullable || ' ' \
             || coalesce(column_default, ''), E'\\n' ORDER BY ordinal_position) AS value \
         FROM information_schema.columns \
         WHERE table_schema = current_schema() AND table_name = $1",
        table,
    )
    .await;
    let indexes = answer(
        connection,
        "SELECT coalesce(string_agg(indexdef, E'\\n' ORDER BY indexname), '') AS value \
         FROM pg_indexes WHERE schemaname = current_schema() AND tablename = $1",
        table,
    )
    .await;
    let constraints = answer(
        connection,
        "SELECT coalesce(string_agg(\
             conname || ' ' || pg_get_constraintdef(oid), E'\\n' ORDER BY conname), '') AS value \
         FROM pg_constraint WHERE conrelid = to_regclass($1)",
        table,
    )
    .await;

    format!("{columns}\n--\n{indexes}\n--\n{constraints}")
}
