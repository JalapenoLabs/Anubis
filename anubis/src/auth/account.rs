//! Signed-in account management: profile, credentials, sessions, deletion.
//!
//! These routes merge into the auth router (conventionally under `/auth`):
//!
//! | Route | Effect |
//! |---|---|
//! | `PATCH /profile` | Update name, time zone, and locale |
//! | `POST /change-password` | Rotate the password; other sessions sign out; clears a temporary one |
//! | `POST /change-email/request` | Email a confirmation link to the new address |
//! | `POST /change-email/confirm` | Swap to the confirmed address |
//! | `GET /sessions` | List the user's sessions, marking the current one |
//! | `DELETE /sessions/{session_id}` | Revoke one session |
//! | `DELETE /account` | Delete the account (password-confirmed) |

use std::num::NonZero;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{delete, get, patch, post};
use axum::{Json, Router};
use axum_extra::extract::CookieJar;
use axum_extra::extract::cookie::Cookie;
use chrono::Utc;
use diesel::prelude::*;
use diesel_async::{AsyncConnection, RunQueryDsl};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::audit;
use crate::auth::model::{User, UserResponse};
use crate::auth::routes::{AuthState, validate_email, validate_password};
use crate::auth::session::{ListedSession, Revocation, Sessions};
use crate::auth::user_token::TokenPurpose;
use crate::auth::{CurrentUser, SignedIn, password, session, user_token};
use crate::http::ApiError;
use crate::mail::{Email, EmailKind};
use crate::schema::users;

/// Longest accepted name, time zone, or locale value.
///
/// Registration reads it too, so a preference sent at sign-up and one saved
/// later on the profile are held to the same bound.
pub(crate) const MAX_FIELD_CHARS: usize = 100;

/// The account routes, with the avatar upload's body capped at
/// `max_avatar_bytes`.
pub(crate) fn router(max_avatar_bytes: NonZero<usize>) -> Router<AuthState> {
    Router::new()
        .merge(crate::auth::avatar::account_routes(max_avatar_bytes))
        .route("/profile", patch(update_profile))
        .route("/change-password", post(change_password))
        .route("/change-email/request", post(request_email_change))
        .route("/change-email/confirm", post(confirm_email_change))
        .route("/sessions", get(list_sessions))
        .route("/sessions/{session_id}", delete(revoke_session))
        .route("/account", delete(delete_account))
}

#[derive(Deserialize)]
struct ProfileBody {
    /// Absent fields stay unchanged; an empty string clears a name.
    first_name: Option<String>,
    last_name: Option<String>,
    time_zone: Option<String>,
    locale: Option<String>,
}

#[derive(Serialize)]
struct UserBody {
    user: UserResponse,
}

#[derive(Serialize)]
struct MessageBody {
    message: &'static str,
}

async fn update_profile(
    State(state): State<AuthState>,
    CurrentUser(user): CurrentUser,
    Json(body): Json<ProfileBody>,
) -> Result<impl IntoResponse, ApiError> {
    let first_name = normalize_name(body.first_name, user.first_name)?;
    let last_name = normalize_name(body.last_name, user.last_name)?;
    let time_zone = normalize_required(body.time_zone, user.time_zone, "time zone")?;
    let locale = normalize_required(body.locale, user.locale, "locale")?;

    let mut connection = state.pool.get().await.map_err(log_internal)?;
    let updated: User = diesel::update(users::table.find(user.id))
        .set((
            users::first_name.eq(first_name),
            users::last_name.eq(last_name),
            users::time_zone.eq(time_zone),
            users::locale.eq(locale),
        ))
        .returning(User::as_returning())
        .get_result(&mut connection)
        .await
        .map_err(log_internal)?;

    Ok(Json(UserBody {
        user: UserResponse::load(&mut connection, &updated)
            .await
            .map_err(log_internal)?,
    }))
}

/// Applies a name edit: absent keeps the current value, blank clears it.
fn normalize_name(
    incoming: Option<String>,
    current: Option<String>,
) -> Result<Option<String>, ApiError> {
    let Some(raw) = incoming else {
        return Ok(current);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.chars().count() > MAX_FIELD_CHARS {
        return Err(ApiError::validation(
            "Names must be 100 characters or fewer.",
        ));
    }
    Ok(Some(trimmed.to_owned()))
}

/// Applies an edit to a required field: absent keeps the current value.
fn normalize_required(
    incoming: Option<String>,
    current: String,
    label: &str,
) -> Result<String, ApiError> {
    let Some(raw) = incoming else {
        return Ok(current);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().count() > MAX_FIELD_CHARS {
        return Err(ApiError::validation(format!(
            "Provide a valid {label} (1 to 100 characters)."
        )));
    }
    Ok(trimmed.to_owned())
}

#[derive(Deserialize)]
struct ChangePasswordBody {
    current_password: String,
    new_password: String,
}

/// What a password change led to, decided inside one transaction.
enum PasswordChange {
    /// A sign-out-everywhere committed after the session was validated.
    Interrupted,
    /// The password changed, leaving the other sessions to sweep.
    Changed(Option<Revocation>),
}

/// Rotates the password, which is also how a temporary one is replaced.
///
/// Takes [`SignedIn`] rather than [`CurrentUser`]: an account on a temporary
/// password is refused everywhere else, and this is the way out. The new
/// password may not be the current one, which is what stops a temporary
/// password from being "changed" into itself; comparing the two strings is
/// enough, because the current one has just been verified against the hash.
async fn change_password(
    State(state): State<AuthState>,
    SignedIn(user): SignedIn,
    sessions: Sessions,
    context: audit::Context,
    jar: CookieJar,
    Json(body): Json<ChangePasswordBody>,
) -> Result<impl IntoResponse, ApiError> {
    validate_password(&body.new_password)?;
    let reused = body.new_password == body.current_password;
    verify_password_or_reject(&state, &user, body.current_password).await?;
    if reused {
        return Err(ApiError::validation(
            "Choose a password different from your current one.",
        ));
    }

    let password_hash = state.hasher.hash(body.new_password).await?;

    let mut connection = state.pool.get().await.map_err(log_internal)?;
    // The rotation and its record commit together: a log missing a password
    // change is exactly the gap an audit log exists to close. The change set
    // stays empty, because the fact is the whole of what an auditor needs and
    // neither password belongs in a table anybody can read.
    let outcome = connection
        .transaction::<_, session::Error, _>(async |transaction| {
            // First, and only while the account is at the generation this
            // session was validated under. A sign-out-everywhere that committed
            // since then ended this session, and a password checked against
            // the hash it replaced must not overwrite the one it set.
            let changed = diesel::update(
                users::table
                    .find(user.id)
                    .filter(users::session_generation.eq(user.session_generation)),
            )
            .set((
                users::password_hash.eq(&password_hash),
                users::password_change_required.eq(false),
            ))
            .execute(transaction)
            .await?;
            if changed == 0 {
                return Ok(PasswordChange::Interrupted);
            }

            audit::record(
                transaction,
                &context.by(&user),
                &audit::Event::new(audit::PASSWORD_CHANGED, "User").subject(user.id),
            )
            .await?;

            // Other browsers sign out; the one that made the change stays in.
            // The last statement, so the others end exactly when the new
            // password commits.
            let Some(cookie) = jar.get(session::SESSION_COOKIE) else {
                return Ok(PasswordChange::Changed(None));
            };
            let revocation = sessions
                .revoke_all_except(transaction, user.id, cookie.value())
                .await?;
            Ok(PasswordChange::Changed(Some(revocation)))
        })
        .await
        .map_err(log_internal)?;
    // Back in the pool before the store is read or swept; see
    // `crate::auth::session`.
    drop(connection);

    let revocation = match outcome {
        PasswordChange::Changed(revocation) => revocation,
        PasswordChange::Interrupted => {
            // Refused either way, since the current password was checked
            // against a hash that has been replaced since. Whether this
            // browser is still signed in decides the answer: a reset ended
            // its session, while a concurrent change from this same browser,
            // a double submit or a second tab, kept it.
            let still_signed_in = match jar.get(session::SESSION_COOKIE) {
                Some(cookie) => sessions
                    .find_user(&state.pool, cookie.value())
                    .await
                    .map_err(log_internal)?
                    .is_some_and(|signed_in| signed_in.id == user.id),
                None => false,
            };
            if still_signed_in {
                tracing::debug!(
                    user.id = %user.id,
                    "a password change for {{user.id}} was refused: another change from \
                     the same browser committed first",
                );
                return Err(ApiError::conflict(
                    "Your password was just changed by another request.",
                ));
            }
            tracing::debug!(
                user.id = %user.id,
                "a password change for {{user.id}} was refused: the account signed out \
                 everywhere after its session was checked",
            );
            return Err(ApiError::unauthorized("You are not signed in."));
        }
    };

    if let Some(revocation) = revocation {
        sessions.sweep(revocation).await;
    }

    Ok(Json(MessageBody {
        message: "Your password has been changed. Other sessions were signed out.",
    }))
}

#[derive(Deserialize)]
struct EmailChangeRequestBody {
    new_email: String,
    password: String,
}

async fn request_email_change(
    State(state): State<AuthState>,
    CurrentUser(user): CurrentUser,
    Json(body): Json<EmailChangeRequestBody>,
) -> Result<impl IntoResponse, ApiError> {
    let new_email = validate_email(&body.new_email)?;
    verify_password_or_reject(&state, &user, body.password).await?;

    let mut connection = state.pool.get().await.map_err(log_internal)?;

    let taken: bool = diesel::select(diesel::dsl::exists(
        users::table.filter(users::email.eq(&new_email)),
    ))
    .get_result(&mut connection)
    .await
    .map_err(log_internal)?;
    if taken {
        return Err(ApiError::conflict(
            "That email address is already registered.",
        ));
    }

    let raw_token = user_token::issue_with_payload(
        &mut connection,
        user.id,
        TokenPurpose::EmailChange,
        Some(&new_email),
    )
    .await
    .map_err(log_internal)?;

    let link = format!("{}/change-email?token={raw_token}", state.app_url);
    let mail = Email::new(
        EmailKind::ConfirmEmailChange,
        new_email.clone(),
        "Confirm your new email address",
        format!(
            "Confirm this address to make it the sign-in email for your account.\n\n\
             Confirm within 1 hour: {link}\n\n\
             If you weren't expecting this, ignore this email.",
        ),
    )
    .with_param("link", &link);
    if let Err(error) = state.mailer.send(mail).await {
        tracing::error!(
            error.message = %error,
            "failed to deliver the email-change confirmation: {{error.message}}",
        );
    }

    Ok((
        StatusCode::ACCEPTED,
        Json(MessageBody {
            message: "Check the new address for a confirmation link.",
        }),
    ))
}

#[derive(Deserialize)]
struct TokenBody {
    token: String,
}

async fn confirm_email_change(
    State(state): State<AuthState>,
    Json(body): Json<TokenBody>,
) -> Result<impl IntoResponse, ApiError> {
    let mut connection = state.pool.get().await.map_err(log_internal)?;

    let (user_id, payload) =
        user_token::consume(&mut connection, &body.token, TokenPurpose::EmailChange)
            .await
            .map_err(log_internal)?
            .ok_or_else(expired_link)?;
    let Some(new_email) = payload else {
        tracing::error!("an email-change token had no payload");
        return Err(ApiError::internal());
    };

    // Confirming the link proves control of the new address.
    let updated: User = diesel::update(users::table.find(user_id))
        .set((
            users::email.eq(&new_email),
            users::email_verified_at.eq(Utc::now()),
        ))
        .returning(User::as_returning())
        .get_result(&mut connection)
        .await
        .map_err(|error| match error {
            diesel::result::Error::DatabaseError(
                diesel::result::DatabaseErrorKind::UniqueViolation,
                _details,
            ) => ApiError::conflict("That email address is already registered."),
            other => log_internal(other),
        })?;

    Ok(Json(UserBody {
        user: UserResponse::load(&mut connection, &updated)
            .await
            .map_err(log_internal)?,
    }))
}

#[derive(Serialize)]
struct SessionsBody {
    sessions: Vec<ListedSession>,
}

async fn list_sessions(
    State(state): State<AuthState>,
    CurrentUser(user): CurrentUser,
    sessions: Sessions,
    jar: CookieJar,
) -> Result<impl IntoResponse, ApiError> {
    let current_token = jar.get(session::SESSION_COOKIE).map(Cookie::value);

    let listed = sessions
        .list(&state.pool, user.id, current_token)
        .await
        .map_err(log_internal)?;

    Ok(Json(SessionsBody { sessions: listed }))
}

async fn revoke_session(
    State(state): State<AuthState>,
    CurrentUser(user): CurrentUser,
    sessions: Sessions,
    context: audit::Context,
    Path(session_id): Path<Uuid>,
) -> Result<impl IntoResponse, ApiError> {
    let revoked = sessions
        .revoke_by_id(&state.pool, user.id, session_id)
        .await
        .map_err(log_internal)?;

    if !revoked {
        return Err(ApiError::not_found());
    }

    let mut connection = state.pool.get().await.map_err(log_internal)?;

    audit::record(
        &mut connection,
        &context.by(&user),
        &audit::Event::new(audit::SESSION_REVOKED, "Session").subject(session_id),
    )
    .await
    .map_err(log_internal)?;

    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct DeleteAccountBody {
    password: String,
}

/// Deletes the account and settles the tenancy it leaves behind.
///
/// One transaction removes the user's memberships, dissolves organizations
/// nobody can reach any more, keeps the surviving ones administrable, ends
/// every session, and then deletes the user, so the account can never be half
/// gone. The rules live in `docs/tenancy.md`.
///
/// Takes [`SignedIn`] so the legal gate never holds it: a person who will not
/// accept new terms can still close their account. A temporary password is
/// still refused, explicitly, and a connected client cannot delete the account
/// it acts for, because `SignedIn` admits only a session.
async fn delete_account(
    State(state): State<AuthState>,
    SignedIn(user): SignedIn,
    sessions: Sessions,
    context: audit::Context,
    jar: CookieJar,
    Json(body): Json<DeleteAccountBody>,
) -> Result<impl IntoResponse, ApiError> {
    crate::auth::refuse_temporary_password(&user)?;
    verify_password_or_reject(&state, &user, body.password).await?;

    let mut connection = state.pool.get().await.map_err(log_internal)?;
    let revocation = connection
        .transaction::<_, session::Error, _>(async |transaction| {
            // Recorded before the account goes, and it outlives it: the row's
            // `user_id` is set to null by the delete while `actor_name` keeps
            // who this was, which is the whole reason the name is copied.
            audit::record(
                transaction,
                &context.by(&user),
                &audit::Event::new(audit::ACCOUNT_DELETED, "User")
                    .subject(user.id)
                    .label(&user.email),
            )
            .await?;

            crate::tenancy::settle_departure(transaction, user.id).await?;
            diesel::delete(users::table.find(user.id))
                .execute(transaction)
                .await?;
            // The account's sessions end with it, since every lookup reads the
            // account; this hands the store what is left of them to sweep, which
            // a Redis store needs because it has no foreign key to cascade.
            sessions.revoke_all(transaction, user.id).await
        })
        .await
        .map_err(log_internal)?;

    drop(connection);
    sessions.sweep(revocation).await;

    let removal = Cookie::build((session::SESSION_COOKIE, ""))
        .path("/")
        .build();
    Ok((jar.remove(removal), StatusCode::NO_CONTENT))
}

/// Verifies the user's password, rejecting with a uniform 401 on mismatch.
/// Checks a signed-in account's current password, refusing a wrong one.
///
/// Every route that asks for it (changing the password or the email address,
/// turning off two-factor authentication, deleting the account) checks it
/// here, so each check is charged to the account's
/// [`crate::rate_limit::Budget::PasswordCheckPerAccount`] before argon2 runs:
/// a stolen session is not a way to guess the password behind it at network
/// speed.
pub(crate) async fn verify_password_or_reject(
    state: &AuthState,
    user: &User,
    candidate: String,
) -> Result<(), ApiError> {
    state.rate_limit.check_password_attempt(user.id)?;

    let matched = state
        .hasher
        .verify(candidate, user.password_hash.clone())
        .await?;
    if matched {
        Ok(())
    } else {
        Err(ApiError::unauthorized("Your password was incorrect."))
    }
}

fn expired_link() -> ApiError {
    ApiError::validation("That link is invalid or has expired. Request a new one.")
}

fn log_internal(error: impl std::fmt::Display) -> ApiError {
    tracing::error!(
        error.message = %error,
        "account request failed: {{error.message}}",
    );
    ApiError::internal()
}
