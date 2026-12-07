//! The operator surface: list, set, verify, and clear the declared credentials.
//!
//! [`router`] returns the routes an application mounts under `/platform`,
//! behind [`crate::guard::layer`] like every guarded router. Every route but
//! the public settings takes a [`PlatformMember`] and asks it for the action
//! on [`SUBJECT`], so an account without a platform role is answered `404`
//! and an operator without the grant `403`:
//!
//! | Route | Grant | What it does |
//! |---|---|---|
//! | `GET /credentials` | `read` | Every declared credential and what is known about it, never a secret's value |
//! | `PUT /credentials/{name}` | `update` | Stores a value, with an optional typed-in expiry, then checks it |
//! | `PUT /credentials/{name}/expiry` | `update` | Replaces only the expiry |
//! | `POST /credentials/{name}/verify` | `update` | Asks the provider now |
//! | `DELETE /credentials/{name}` | `destroy` | Clears the value |
//! | `GET /public-settings` | none | The public settings, for browsers |
//!
//! Only declared names are reachable here; a name a feature keeps for itself
//! is that feature's to manage. Each write answers with the credential as
//! every process now reads it.

use std::collections::BTreeMap;

use axum::extract::{Path, State};
use axum::response::IntoResponse;
use axum::routing::{get, post, put};
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use diesel_async::AsyncPgConnection;
use diesel_async::pooled_connection::deadpool::Object;
use serde::{Deserialize, Serialize};

use super::store::{self, Row, Setter};
use super::{Credentials, Definition, Error, SUBJECT, Verdict};
use crate::audit;
use crate::guard::PlatformMember;
use crate::http::ApiError;
use crate::roles::Action;

/// Returns the credential routes, to mount under `/platform`.
///
/// ```ignore
/// .nest("/platform", anubis::credentials::router(credentials.clone()))
/// ```
pub fn router(credentials: Credentials) -> Router {
    Router::new()
        .route("/credentials", get(list))
        .route("/credentials/{name}", put(set).delete(clear))
        .route("/credentials/{name}/expiry", put(set_expiry))
        .route("/credentials/{name}/verify", post(verify))
        .route("/public-settings", get(public_settings))
        .with_state(credentials)
}

/// One declared credential as an operator sees it. A secret's value never appears.
#[derive(Debug, Serialize)]
struct CredentialView {
    name: String,
    group: String,
    label: String,
    /// `secret`, `setting`, or `public_setting`.
    kind: &'static str,
    /// Whether the provider can be asked about it.
    checkable: bool,
    /// `unset`, `unreadable`, `refused`, `expired`, `working`, or `unverified`.
    status: &'static str,
    /// The value, for a setting only. A secret's is never handed back.
    value: Option<String>,
    expires_at: Option<DateTime<Utc>>,
    /// `typed` or `provider`, beside an expiry.
    expiry_source: Option<String>,
    checked_at: Option<DateTime<Utc>>,
    verified_at: Option<DateTime<Utc>>,
    refused_at: Option<DateTime<Utc>>,
    /// The provider's words, while it refuses.
    refusal: Option<String>,
    value_set_at: Option<DateTime<Utc>>,
    /// Who last set the value, by name; `null` for the system.
    value_set_by: Option<String>,
}

#[derive(Serialize)]
struct CredentialsBody {
    credentials: Vec<CredentialView>,
    /// What the framework cannot use, in sentences; see [`Credentials::problems`].
    problems: Vec<String>,
}

#[derive(Serialize)]
struct CredentialBody {
    credential: CredentialView,
    /// What the check said, when the request ran one.
    check: Option<CheckView>,
}

/// What a check said, including the answer that records nothing.
#[derive(Debug, Serialize)]
struct CheckView {
    /// `working`, `refused`, or `unavailable`.
    outcome: &'static str,
    message: Option<String>,
}

impl From<Verdict> for CheckView {
    fn from(verdict: Verdict) -> Self {
        match verdict {
            Verdict::Working { .. } => Self {
                outcome: "working",
                message: None,
            },
            Verdict::Refused(message) => Self {
                outcome: "refused",
                message: Some(message),
            },
            Verdict::Unavailable(message) => Self {
                outcome: "unavailable",
                message: Some(message),
            },
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SetBody {
    value: String,
    /// A typed-in expiry, or none.
    #[serde(default)]
    expires_at: Option<DateTime<Utc>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExpiryBody {
    /// Required, and `null` to clear it.
    #[serde(deserialize_with = "Option::deserialize")]
    expires_at: Option<DateTime<Utc>>,
}

#[derive(Serialize)]
struct PublicSettingsBody {
    settings: BTreeMap<String, String>,
}

/// Every declared credential, in the catalog's order.
async fn list(
    State(credentials): State<Credentials>,
    operator: PlatformMember,
) -> Result<impl IntoResponse, ApiError> {
    operator.require(Action::Read, SUBJECT)?;
    // Read fresh, so a value another instance replaced a moment ago shows as
    // it stands rather than as this process last heard.
    credentials.refresh().await?;

    let mut rows = stored_rows(&credentials).await?;
    let views = credentials
        .catalog()
        .iter()
        .map(|definition| view(&credentials, definition, rows.remove(definition.name())))
        .collect();

    Ok(Json(CredentialsBody {
        credentials: views,
        problems: credentials.problems(),
    }))
}

/// Stores a value, then asks the provider about it when the credential declares a check.
async fn set(
    State(credentials): State<Credentials>,
    operator: PlatformMember,
    context: audit::Context,
    Path(name): Path<String>,
    Json(body): Json<SetBody>,
) -> Result<impl IntoResponse, ApiError> {
    operator.require(Action::Update, SUBJECT)?;
    let definition = declared(&credentials, &name)?;
    let checkable = definition.is_checkable();

    let mut connection = connection(&credentials).await?;
    credentials
        .set(
            &mut connection,
            &context.by(&operator.user),
            &name,
            &body.value,
            body.expires_at,
        )
        .await?;
    drop(connection);
    credentials.refresh().await?;

    // Checked at once, so the operator who pasted it reads whether it works
    // before they leave the screen. The value is stored and in use by now, so
    // a check that cannot be made or recorded is said, never answered as a
    // failed save.
    let check = if checkable {
        let verdict = credentials.verify(&name).await.unwrap_or_else(|error| {
            tracing::error!(
                credential.name = %name,
                error.message = %error,
                "{{credential.name}} was stored, and its check could not be recorded: \
                 {{error.message}}",
            );
            Verdict::Unavailable(
                "Saved. Its check could not be recorded; check it again.".to_owned(),
            )
        });
        Some(verdict)
    } else {
        None
    };
    answer(&credentials, &name, check).await
}

/// Replaces only the expiry.
async fn set_expiry(
    State(credentials): State<Credentials>,
    operator: PlatformMember,
    context: audit::Context,
    Path(name): Path<String>,
    Json(body): Json<ExpiryBody>,
) -> Result<impl IntoResponse, ApiError> {
    operator.require(Action::Update, SUBJECT)?;
    declared(&credentials, &name)?;

    let mut connection = connection(&credentials).await?;
    credentials
        .set_expiry(
            &mut connection,
            &context.by(&operator.user),
            &name,
            body.expires_at,
        )
        .await?;
    drop(connection);
    credentials.refresh().await?;

    answer(&credentials, &name, None).await
}

/// Asks the provider now.
async fn verify(
    State(credentials): State<Credentials>,
    operator: PlatformMember,
    Path(name): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    operator.require(Action::Update, SUBJECT)?;
    declared(&credentials, &name)?;

    // The value another instance stored a moment ago is the one to check,
    // and the one the answer is recorded against.
    credentials.refresh().await?;
    let verdict = credentials.verify(&name).await?;
    answer(&credentials, &name, Some(verdict)).await
}

/// Clears the value.
async fn clear(
    State(credentials): State<Credentials>,
    operator: PlatformMember,
    context: audit::Context,
    Path(name): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    operator.require(Action::Destroy, SUBJECT)?;
    declared(&credentials, &name)?;

    let mut connection = connection(&credentials).await?;
    credentials
        .clear(&mut connection, &context.by(&operator.user), &name)
        .await?;
    drop(connection);
    credentials.refresh().await?;

    answer(&credentials, &name, None).await
}

/// The public settings, which are a browser's to read.
async fn public_settings(State(credentials): State<Credentials>) -> impl IntoResponse {
    Json(PublicSettingsBody {
        settings: credentials.public_settings(),
    })
}

/// Answers with the credential `name` as it now stands, and what a check said.
async fn answer(
    credentials: &Credentials,
    name: &str,
    check: Option<Verdict>,
) -> Result<Json<CredentialBody>, ApiError> {
    let definition = declared(credentials, name)?;
    let mut rows = stored_rows(credentials).await?;
    Ok(Json(CredentialBody {
        credential: view(credentials, definition, rows.remove(name)),
        check: check.map(CheckView::from),
    }))
}

/// The declared definition named `name`, or the `404` an unknown name gets.
fn declared<'a>(credentials: &'a Credentials, name: &str) -> Result<&'a Definition, ApiError> {
    credentials
        .catalog()
        .get(name)
        .ok_or_else(ApiError::not_found)
}

/// Every stored row by name, with who last set it.
async fn stored_rows(
    credentials: &Credentials,
) -> Result<BTreeMap<String, (Row, Option<Setter>)>, ApiError> {
    let mut connection = connection(credentials).await?;
    let rows = store::all(&mut connection).await.map_err(Error::from)?;
    Ok(rows
        .into_iter()
        .map(|(row, setter)| (row.name.clone(), (row, setter)))
        .collect())
}

/// A connection from the store's pool.
async fn connection(credentials: &Credentials) -> Result<Object<AsyncPgConnection>, ApiError> {
    let backing = credentials.backing()?;
    Ok(backing.pool.get().await.map_err(Error::pool)?)
}

/// What an operator reads about `definition`, from its row and this process's key.
fn view(
    credentials: &Credentials,
    definition: &Definition,
    stored: Option<(Row, Option<Setter>)>,
) -> CredentialView {
    let (row, setter) = stored.unzip();
    // Asked of the row rather than of the values in use: a process still
    // serving a value it opened before the key changed must say that what is
    // stored is beyond it.
    let readable = row.as_ref().is_some_and(|row| {
        credentials
            .backing()
            .is_ok_and(|backing| super::opened(&backing.key, row).is_ok())
    });
    let status = status(row.as_ref(), readable, Utc::now());

    let row = row.as_ref();
    CredentialView {
        name: definition.name().to_owned(),
        group: definition.group().to_owned(),
        label: definition.label().to_owned(),
        kind: definition.kind().as_str(),
        checkable: definition.is_checkable(),
        status,
        // Only what the declaration calls a setting: a value stored before
        // the name was declared a secret is still never handed back.
        value: row
            .filter(|_row| !definition.kind().is_secret())
            .and_then(|row| row.plain_value.clone()),
        expires_at: row.and_then(|row| row.expires_at),
        expiry_source: row.and_then(|row| row.expiry_source.clone()),
        checked_at: row.and_then(|row| row.checked_at),
        verified_at: row.and_then(|row| row.verified_at),
        refused_at: row.and_then(|row| row.refused_at),
        refusal: row.and_then(|row| row.refusal.clone()),
        value_set_at: row.and_then(|row| row.value_set_at),
        value_set_by: setter.flatten().map(|(first_name, last_name, email)| {
            audit::person_label(first_name.as_deref(), last_name.as_deref(), &email)
        }),
    }
}

/// One word for where a credential stands, most urgent first.
///
/// `readable` is whether this process's key opens the stored value; one it
/// cannot open was sealed under a key it does not have.
fn status(row: Option<&Row>, readable: bool, now: DateTime<Utc>) -> &'static str {
    let Some(row) = row.filter(|row| row.has_value()) else {
        return "unset";
    };
    if !readable {
        return "unreadable";
    }
    if row.refused_at.is_some() {
        return "refused";
    }
    if row.expires_at.is_some_and(|expiry| expiry <= now) {
        return "expired";
    }
    if row.verified_at.is_some() {
        return "working";
    }
    "unverified"
}

impl From<Error> for ApiError {
    /// The answer an operator's request gets for a store error.
    fn from(error: Error) -> Self {
        if error.is_invalid() {
            return Self::validation(error.message());
        }
        // Each is the request asking for something the credential's state
        // does not allow: a check it does not declare, a value it does not
        // hold, or a write to values the environment owns.
        if error.is_unknown() || error.is_unset() || error.is_environment() {
            return Self::conflict(error.message());
        }

        tracing::error!(
            error.message = %error,
            "a credentials request failed: {{error.message}}",
        );
        Self::internal()
    }
}
