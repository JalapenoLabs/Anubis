//! The `credentials` table: its rows, and the statements every write is made of.

use chrono::{DateTime, Utc};
use diesel::prelude::*;
use diesel_async::{AsyncPgConnection, RunQueryDsl};
use uuid::Uuid;

use super::Kind;
use crate::auth::secret_box::{self, SecretKey};
use crate::schema::{credentials, users};

/// An expiry an operator typed in.
pub(super) const EXPIRY_TYPED: &str = "typed";

/// An expiry the provider stated.
pub(super) const EXPIRY_PROVIDER: &str = "provider";

/// One stored credential, value sealed.
#[derive(Clone, Queryable, Selectable)]
#[diesel(table_name = credentials)]
#[diesel(check_for_backend(diesel::pg::Pg))]
pub(super) struct Row {
    pub(super) id: Uuid,
    pub(super) name: String,
    pub(super) sealed_value: Option<String>,
    pub(super) plain_value: Option<String>,
    pub(super) expires_at: Option<DateTime<Utc>>,
    pub(super) expiry_source: Option<String>,
    pub(super) warned_days_before_expiry: Option<i32>,
    pub(super) checked_at: Option<DateTime<Utc>>,
    pub(super) verified_at: Option<DateTime<Utc>>,
    pub(super) refused_at: Option<DateTime<Utc>>,
    pub(super) refusal: Option<String>,
    pub(super) refused_in_use: bool,
    pub(super) value_set_at: Option<DateTime<Utc>>,
}

impl Row {
    /// Whether the row holds a value, as opposed to one an operator cleared.
    pub(super) fn has_value(&self) -> bool {
        self.sealed_value.is_some() || self.plain_value.is_some()
    }
}

/// Everything a value's write decides, which is the whole row but its id.
///
/// One struct serves the insert and the update of an upsert, so a value
/// written over an older one resets exactly what an insert would start with:
/// a new value has not been checked, verified, refused, or warned about.
#[derive(Insertable, AsChangeset)]
#[diesel(table_name = credentials, treat_none_as_null = true)]
pub(super) struct Write {
    pub(super) name: String,
    pub(super) sealed_value: Option<String>,
    pub(super) plain_value: Option<String>,
    pub(super) expires_at: Option<DateTime<Utc>>,
    pub(super) expiry_source: Option<String>,
    pub(super) warned_days_before_expiry: Option<i32>,
    pub(super) checked_at: Option<DateTime<Utc>>,
    pub(super) verified_at: Option<DateTime<Utc>>,
    pub(super) refused_at: Option<DateTime<Utc>>,
    pub(super) refusal: Option<String>,
    pub(super) refused_in_use: bool,
    pub(super) value_set_at: Option<DateTime<Utc>>,
    pub(super) value_set_by: Option<Uuid>,
}

/// Whoever last set a value, as their first name, last name, and email.
pub(super) type Setter = (Option<String>, Option<String>, String);

impl Write {
    /// `value` stored under `name` as `kind` says, with everything known about
    /// whatever it replaces forgotten.
    ///
    /// `expires_at` is typed in, so it is recorded as such; `by` is the account
    /// that wrote it, or `None` for the system.
    pub(super) fn value(
        name: &str,
        kind: Kind,
        key: &SecretKey,
        value: &str,
        expires_at: Option<DateTime<Utc>>,
        by: Option<Uuid>,
    ) -> Self {
        let value = value.trim();
        let (sealed_value, plain_value) = if kind.is_secret() {
            (Some(secret_box::encrypt(key, value)), None)
        } else {
            (None, Some(value.to_owned()))
        };

        Self {
            name: name.to_owned(),
            sealed_value,
            plain_value,
            expires_at,
            expiry_source: expires_at.map(|_expiry| EXPIRY_TYPED.to_owned()),
            warned_days_before_expiry: None,
            checked_at: None,
            verified_at: None,
            refused_at: None,
            refusal: None,
            refused_in_use: false,
            value_set_at: Some(Utc::now()),
            value_set_by: by,
        }
    }

    /// No value under `name`, and nothing known about the one it held.
    pub(super) fn cleared(name: &str, by: Option<Uuid>) -> Self {
        Self {
            name: name.to_owned(),
            sealed_value: None,
            plain_value: None,
            expires_at: None,
            expiry_source: None,
            warned_days_before_expiry: None,
            checked_at: None,
            verified_at: None,
            refused_at: None,
            refusal: None,
            refused_in_use: false,
            value_set_at: Some(Utc::now()),
            value_set_by: by,
        }
    }
}

/// Every stored row, oldest first, with who last set each value.
pub(super) async fn all(
    connection: &mut AsyncPgConnection,
) -> QueryResult<Vec<(Row, Option<Setter>)>> {
    credentials::table
        .left_join(users::table)
        .order(credentials::created_at.asc())
        .select((
            Row::as_select(),
            (users::first_name, users::last_name, users::email).nullable(),
        ))
        .load(connection)
        .await
}

/// The rows holding a value, which is everything a process keeps in memory.
pub(super) async fn with_values(connection: &mut AsyncPgConnection) -> QueryResult<Vec<Row>> {
    credentials::table
        .filter(
            credentials::sealed_value
                .is_not_null()
                .or(credentials::plain_value.is_not_null()),
        )
        .select(Row::as_select())
        .load(connection)
        .await
}

/// The row named `name`, locked until the transaction ends.
pub(super) async fn lock(
    connection: &mut AsyncPgConnection,
    name: &str,
) -> QueryResult<Option<Row>> {
    credentials::table
        .filter(credentials::name.eq(name))
        .select(Row::as_select())
        .for_update()
        .first(connection)
        .await
        .optional()
}

/// Writes `write` over the row of its name, or as a new one, answering its id.
pub(super) async fn upsert(connection: &mut AsyncPgConnection, write: &Write) -> QueryResult<Uuid> {
    diesel::insert_into(credentials::table)
        .values(write)
        .on_conflict(credentials::name)
        .do_update()
        .set(write)
        .returning(credentials::id)
        .get_result(connection)
        .await
}

/// Writes `write` only when no row of its name exists, answering the new row's id.
pub(super) async fn insert_new(
    connection: &mut AsyncPgConnection,
    write: &Write,
) -> QueryResult<Option<Uuid>> {
    diesel::insert_into(credentials::table)
        .values(write)
        .on_conflict(credentials::name)
        .do_nothing()
        .returning(credentials::id)
        .get_result(connection)
        .await
        .optional()
}

/// The rows whose value expires, for the daily warnings.
pub(super) async fn expiring(connection: &mut AsyncPgConnection) -> QueryResult<Vec<Row>> {
    credentials::table
        .filter(credentials::expires_at.is_not_null())
        .select(Row::as_select())
        .load(connection)
        .await
}
