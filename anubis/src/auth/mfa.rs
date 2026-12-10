//! TOTP two-factor authentication: enrollment, challenge, recovery codes.
//!
//! Enrollment is a two-step handshake: `POST /mfa/totp/setup` issues a
//! secret (with an `otpauth://` URI and a QR at `GET /mfa/totp/qr.svg`), and
//! `POST /mfa/totp/confirm` activates it once the user proves their app
//! generates matching codes, returning single-use recovery codes. Only
//! confirmed enrollments gate login.
//!
//! When a confirmed enrollment exists, password login answers with a
//! short-lived challenge token instead of a session; `POST /mfa/verify`
//! exchanges the challenge plus a TOTP or recovery code for the session.
//! Challenges allow a few wrong codes before dying, so a typo never forces a
//! fresh password login.
//!
//! A code is accepted once. Its time step is recorded in
//! `user_mfa.last_used_step` by the statement that accepts it, a conditional
//! update inside the sign-in's transaction, and a code at or before that step
//! is refused, so a code read over a shoulder or out of a phishing page cannot
//! sign in again while its window lasts. Confirming an enrollment records its
//! code's step too, and setting up a new secret clears it.
//!
//! A TOTP seed has to be read back to compute the expected code, so it cannot
//! be hashed like a recovery code. It is sealed instead with
//! [`crate::auth::secret_box`] under the application's `ANUBIS_SECRET_KEY`, and
//! only ever decrypted to verify a code or render a provisioning QR. A stored
//! seed that no longer opens is unusable, so the enrollment is discarded and
//! the user enrolls again; see [`open_or_discard`].

use axum::extract::State;
use axum::http::StatusCode;
use axum::http::header::CONTENT_TYPE;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::Utc;
use data_encoding::BASE32_NOPAD;
use diesel::prelude::*;
use diesel_async::{AsyncConnection, AsyncPgConnection, RunQueryDsl};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::audit;
use crate::auth::model::UserResponse;
use crate::auth::routes::AuthState;
use crate::auth::secret_box::{self, SecretKey};
use crate::auth::user_token::TokenPurpose;
use crate::auth::{CurrentUser, token, totp, user_token};
use crate::http::ApiError;
use crate::rate_limit::{Budget, RateLimiter};
use crate::schema::{user_mfa, user_recovery_codes, users};

/// Recovery codes issued at confirmation.
const RECOVERY_CODE_COUNT: usize = 10;

pub(crate) fn router(rate_limit: &RateLimiter) -> Router<AuthState> {
    Router::new()
        .route("/mfa", get(status))
        .route("/mfa/totp/setup", post(setup))
        .route("/mfa/totp/qr.svg", get(qr_svg))
        .route("/mfa/totp/confirm", post(confirm))
        .route("/mfa/totp/disable", post(disable))
        // The only route here an attacker reaches without a session: it takes
        // a challenge token and a six-digit code.
        .route(
            "/mfa/verify",
            post(verify_challenge).layer(rate_limit.layer(Budget::Credentials)),
        )
}

#[derive(Serialize)]
struct StatusBody {
    totp_enabled: bool,
}

async fn status(
    State(state): State<AuthState>,
    CurrentUser(user): CurrentUser,
) -> Result<impl IntoResponse, ApiError> {
    let mut connection = state.pool.get().await.map_err(log_internal)?;
    let enabled = confirmed_secret(&mut connection, &state.secret_key, user.id)
        .await
        .map_err(log_internal)?
        .is_some();

    Ok(Json(StatusBody {
        totp_enabled: enabled,
    }))
}

#[derive(Serialize)]
struct SetupBody {
    /// Base32 secret for manual entry into an authenticator app.
    secret: String,
    /// The provisioning URI behind the QR code.
    otpauth_uri: String,
}

async fn setup(
    State(state): State<AuthState>,
    CurrentUser(user): CurrentUser,
) -> Result<impl IntoResponse, ApiError> {
    let mut connection = state.pool.get().await.map_err(log_internal)?;

    if confirmed_secret(&mut connection, &state.secret_key, user.id)
        .await
        .map_err(log_internal)?
        .is_some()
    {
        return Err(ApiError::conflict(
            "Two-factor auth is already enabled. Disable it before re-enrolling.",
        ));
    }

    let secret = totp::generate_secret();
    let sealed = secret_box::encrypt(&state.secret_key, &secret);
    diesel::insert_into(user_mfa::table)
        .values((
            user_mfa::user_id.eq(user.id),
            user_mfa::totp_secret.eq(&sealed),
        ))
        .on_conflict(user_mfa::user_id)
        .do_update()
        .set((
            user_mfa::totp_secret.eq(&sealed),
            user_mfa::confirmed_at.eq(None::<chrono::DateTime<Utc>>),
            // A new secret's codes share nothing with the old one's steps.
            user_mfa::last_used_step.eq(None::<i64>),
        ))
        .execute(&mut connection)
        .await
        .map_err(log_internal)?;

    Ok(Json(SetupBody {
        otpauth_uri: totp::otpauth_uri(&issuer(&state), &user.email, &secret),
        secret,
    }))
}

async fn qr_svg(
    State(state): State<AuthState>,
    CurrentUser(user): CurrentUser,
) -> Result<Response, ApiError> {
    let mut connection = state.pool.get().await.map_err(log_internal)?;

    let Some(secret) = pending_secret(&mut connection, &state.secret_key, user.id)
        .await
        .map_err(log_internal)?
    else {
        return Err(ApiError::not_found());
    };

    let uri = totp::otpauth_uri(&issuer(&state), &user.email, &secret);
    let code = qrcode::QrCode::new(uri.as_bytes()).map_err(log_internal)?;
    let svg = code
        .render::<qrcode::render::svg::Color<'_>>()
        .min_dimensions(240, 240)
        .build();

    Ok(([(CONTENT_TYPE, "image/svg+xml")], svg).into_response())
}

#[derive(Deserialize)]
struct CodeBody {
    code: String,
}

#[derive(Serialize)]
struct RecoveryCodesBody {
    /// Shown exactly once; only hashes are stored.
    recovery_codes: Vec<String>,
}

async fn confirm(
    State(state): State<AuthState>,
    CurrentUser(user): CurrentUser,
    context: audit::Context,
    Json(body): Json<CodeBody>,
) -> Result<impl IntoResponse, ApiError> {
    let mut connection = state.pool.get().await.map_err(log_internal)?;

    let Some(secret) = pending_secret(&mut connection, &state.secret_key, user.id)
        .await
        .map_err(log_internal)?
    else {
        return Err(ApiError::validation(
            "Start enrollment first, then confirm with a code from your app.",
        ));
    };

    let Some(step) = totp::matching_step(&secret, &body.code, unix_now()) else {
        return Err(ApiError::unauthorized(
            "That code didn't match. Check your authenticator app and try again.",
        ));
    };
    // A step is the Unix time over thirty, so it fits a `BIGINT` for billions
    // of years; one that did not is held at the largest, refusing every later
    // code rather than accepting one.
    let step = i64::try_from(step).unwrap_or(i64::MAX);

    // The confirming code is spent like any other, so it cannot also answer
    // the first sign-in's challenge. The step is only ever raised: a sign-in
    // that accepted a later code before this confirmation committed keeps its
    // own.
    connection
        .transaction::<_, diesel::result::Error, _>(async |transaction| {
            diesel::update(user_mfa::table.find(user.id))
                .set(user_mfa::confirmed_at.eq(Utc::now()))
                .execute(transaction)
                .await?;
            diesel::update(
                user_mfa::table.find(user.id).filter(
                    user_mfa::last_used_step
                        .is_null()
                        .or(user_mfa::last_used_step.lt(step)),
                ),
            )
            .set(user_mfa::last_used_step.eq(step))
            .execute(transaction)
            .await?;
            Ok(())
        })
        .await
        .map_err(log_internal)?;

    let codes = replace_recovery_codes(&mut connection, user.id)
        .await
        .map_err(log_internal)?;

    // The seed and the recovery codes stay out of the log by never being put
    // in it; that a second factor is now in force is the auditable fact.
    audit::record(
        &mut connection,
        &context.by(&user),
        &audit::Event::new(audit::MFA_ENROLLED, "User").subject(user.id),
    )
    .await
    .map_err(log_internal)?;

    Ok(Json(RecoveryCodesBody {
        recovery_codes: codes,
    }))
}

#[derive(Deserialize)]
struct PasswordBody {
    password: String,
}

async fn disable(
    State(state): State<AuthState>,
    CurrentUser(user): CurrentUser,
    context: audit::Context,
    Json(body): Json<PasswordBody>,
) -> Result<impl IntoResponse, ApiError> {
    crate::auth::account::verify_password_or_reject(&state, &user, body.password).await?;

    let mut connection = state.pool.get().await.map_err(log_internal)?;
    discard_enrollment(&mut connection, user.id)
        .await
        .map_err(log_internal)?;

    audit::record(
        &mut connection,
        &context.by(&user),
        &audit::Event::new(audit::MFA_DISABLED, "User").subject(user.id),
    )
    .await
    .map_err(log_internal)?;

    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct ChallengeBody {
    mfa_token: String,
    code: String,
}

#[derive(Serialize)]
struct UserBody {
    user: UserResponse,
}

/// What answering a challenge led to, decided inside one transaction.
enum ChallengeOutcome {
    /// The challenge is unknown, expired, or out of attempts, or the account
    /// signed out everywhere after it was issued.
    Expired,
    /// The code matched neither the TOTP nor an unused recovery code.
    Refused,
    /// The code was the TOTP's, at a step already accepted.
    Replayed,
    /// The code matched and a session was created.
    SignedIn(Box<(crate::auth::User, axum_extra::extract::CookieJar)>),
}

/// The answer for a challenge that can no longer be completed.
fn expired_challenge() -> ApiError {
    ApiError::unauthorized("That sign-in attempt has expired. Sign in again.")
}

/// Exchanges a login challenge plus a TOTP or recovery code for a session.
async fn verify_challenge(
    State(state): State<AuthState>,
    sessions: crate::auth::session::Sessions,
    context: crate::audit::Context,
    Json(body): Json<ChallengeBody>,
) -> Result<Response, ApiError> {
    let mut connection = state.pool.get().await.map_err(log_internal)?;

    // Claiming an attempt, checking the code, spending the challenge, and
    // signing in are one unit: when the session store fails, all of it rolls
    // back, so a recovery code is never spent on a sign-in that did not
    // happen. A wrong code commits, so its attempt stays spent and a TOTP
    // enrollment discarded on the way stays discarded.
    let outcome = connection
        .transaction::<_, ApiError, _>(async |transaction| {
            // The attempt is claimed before anything is checked, under the
            // challenge's row lock, so guesses sent together are checked one
            // at a time and never past the challenge's limit.
            let Some(challenge) =
                user_token::claim_attempt(transaction, &body.mfa_token, TokenPurpose::MfaChallenge)
                    .await?
            else {
                return Ok(ChallengeOutcome::Expired);
            };

            // The session generation the first factor was checked under,
            // which the challenge carries. A session is stamped with it, not
            // with the one the account has by the time the second factor
            // answers, so a reset in between ends this sign-in rather than
            // being outlived by it. A challenge the account has signed out
            // everywhere since answers nothing, and can never answer again.
            let Some(checked_generation) = challenge
                .payload
                .as_deref()
                .and_then(|payload| payload.parse::<i64>().ok())
            else {
                tracing::debug!(
                    "an MFA challenge carried no session generation; asking for a new sign-in"
                );
                return Ok(ChallengeOutcome::Expired);
            };
            let user: crate::auth::User = users::table
                .find(challenge.user_id)
                .select(crate::auth::User::as_select())
                .first(transaction)
                .await?;
            if user.session_generation != checked_generation {
                tracing::debug!(
                    user.id = %challenge.user_id,
                    "an MFA challenge for {{user.id}} predates a sign-out-everywhere",
                );
                return Ok(ChallengeOutcome::Expired);
            }

            let refused = match code_check(
                transaction,
                &state.secret_key,
                challenge.user_id,
                &body.code,
            )
            .await?
            {
                CodeCheck::Accepted => None,
                CodeCheck::Replayed => Some(ChallengeOutcome::Replayed),
                CodeCheck::Refused => Some(ChallengeOutcome::Refused),
            };
            if let Some(refused) = refused {
                user_token::settle_failure(transaction, &challenge).await?;
                return Ok(refused);
            }

            user_token::delete_by_id(transaction, challenge.id).await?;
            let jar = crate::auth::routes::signed_in_jar(
                &state,
                &sessions,
                transaction,
                &context,
                &user,
                crate::auth::SignInMethod::SecondFactor,
            )
            .await?;
            Ok(ChallengeOutcome::SignedIn(Box::new((user, jar))))
        })
        .await?;

    let (user, jar) = match outcome {
        ChallengeOutcome::SignedIn(signed_in) => *signed_in,
        ChallengeOutcome::Expired => return Err(expired_challenge()),
        ChallengeOutcome::Refused => {
            return Err(ApiError::unauthorized(
                "That code didn't match. Try again or use a recovery code.",
            ));
        }
        // Said apart from a wrong code because the usual cause is honest: a
        // person signing in again with the code still on their screen. It
        // tells a guesser nothing, since only the code already used reads so.
        ChallengeOutcome::Replayed => {
            return Err(ApiError::unauthorized(
                "That code was already used. Enter the next code your authenticator app shows.",
            ));
        }
    };

    let response_body = UserBody {
        user: UserResponse::load(&mut connection, &user)
            .await
            .map_err(log_internal)?,
    };
    Ok((jar, (StatusCode::OK, Json(response_body))).into_response())
}

/// What a second factor's code turned out to be.
enum CodeCheck {
    /// A TOTP not used before or an unused recovery code, now spent.
    Accepted,
    /// The TOTP's code at a step already accepted.
    Replayed,
    /// Neither.
    Refused,
}

/// Checks a TOTP or recovery code, spending it when it is accepted.
async fn code_check(
    connection: &mut AsyncPgConnection,
    key: &SecretKey,
    user_id: Uuid,
    submitted: &str,
) -> Result<CodeCheck, diesel::result::Error> {
    if let Some(secret) = confirmed_secret(connection, key, user_id).await?
        && let Some(step) = totp::matching_step(&secret, submitted, unix_now())
    {
        // Held at the largest when it does not fit, as `confirm` does.
        let step = i64::try_from(step).unwrap_or(i64::MAX);
        // Accepted only past the last step accepted, decided and recorded in
        // one statement under the enrollment's row lock, so a code used once,
        // or sent twice at once, signs in once.
        let accepted = diesel::update(
            user_mfa::table
                .find(user_id)
                .filter(user_mfa::confirmed_at.is_not_null())
                .filter(
                    user_mfa::last_used_step
                        .is_null()
                        .or(user_mfa::last_used_step.lt(step)),
                ),
        )
        .set(user_mfa::last_used_step.eq(step))
        .execute(connection)
        .await?;
        if accepted > 0 {
            return Ok(CodeCheck::Accepted);
        }

        // Nothing updated: either the step was spent, or the enrollment was
        // turned off while the code was checked, which is no replay.
        let enrolled: bool = diesel::select(diesel::dsl::exists(
            user_mfa::table
                .find(user_id)
                .filter(user_mfa::confirmed_at.is_not_null()),
        ))
        .get_result(connection)
        .await?;
        if !enrolled {
            tracing::debug!(
                user.id = %user_id,
                "two-factor authentication for {{user.id}} was turned off while its code was checked",
            );
            return Ok(CodeCheck::Refused);
        }
        tracing::debug!(
            user.id = %user_id,
            "a TOTP code for {{user.id}} at or before its last accepted step was refused",
        );
        return Ok(CodeCheck::Replayed);
    }

    // Recovery codes: normalize the human-friendly form before hashing.
    let normalized = submitted
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect::<String>()
        .to_ascii_uppercase();
    if normalized.is_empty() {
        return Ok(CodeCheck::Refused);
    }
    let code_hash = token::hash(&normalized);

    let marked = diesel::update(
        user_recovery_codes::table
            .filter(user_recovery_codes::user_id.eq(user_id))
            .filter(user_recovery_codes::code_hash.eq(&code_hash))
            .filter(user_recovery_codes::used_at.is_null()),
    )
    .set(user_recovery_codes::used_at.eq(Utc::now()))
    .execute(connection)
    .await?;

    if marked == 0 {
        return Ok(CodeCheck::Refused);
    }
    Ok(CodeCheck::Accepted)
}

/// The user's confirmed TOTP secret, if two-factor auth is active.
pub(crate) async fn confirmed_secret(
    connection: &mut AsyncPgConnection,
    key: &SecretKey,
    user_id: Uuid,
) -> Result<Option<String>, diesel::result::Error> {
    let sealed = user_mfa::table
        .filter(user_mfa::user_id.eq(user_id))
        .filter(user_mfa::confirmed_at.is_not_null())
        .select(user_mfa::totp_secret)
        .first(connection)
        .await
        .optional()?;

    open_or_discard(connection, key, user_id, sealed).await
}

/// The user's unconfirmed TOTP secret, if an enrollment is underway.
async fn pending_secret(
    connection: &mut AsyncPgConnection,
    key: &SecretKey,
    user_id: Uuid,
) -> Result<Option<String>, diesel::result::Error> {
    let sealed = user_mfa::table
        .filter(user_mfa::user_id.eq(user_id))
        .filter(user_mfa::confirmed_at.is_null())
        .select(user_mfa::totp_secret)
        .first(connection)
        .await
        .optional()?;

    open_or_discard(connection, key, user_id, sealed).await
}

/// Opens a stored seed, discarding an enrollment that can no longer be read.
///
/// A seed fails to open when it was written under a different
/// `ANUBIS_SECRET_KEY`, or when it predates encryption entirely (only possible
/// in a pre-alpha development database). Neither is recoverable, and refusing
/// to sign the user in would lock them out of an account whose password still
/// works. Deleting the enrollment instead drops the account back to
/// single-factor login and lets the user enroll again from the UI, which is
/// why no data migration is needed.
async fn open_or_discard(
    connection: &mut AsyncPgConnection,
    key: &SecretKey,
    user_id: Uuid,
    sealed: Option<String>,
) -> Result<Option<String>, diesel::result::Error> {
    let Some(sealed) = sealed else {
        return Ok(None);
    };

    match secret_box::decrypt(key, &sealed) {
        Ok(secret) => Ok(Some(secret)),
        Err(error) => {
            tracing::warn!(
                error.message = %error,
                user.id = %user_id,
                "discarding an unreadable two-factor enrollment for user {{user.id}}; \
                 the user must set it up again: {{error.message}}",
            );
            discard_enrollment(connection, user_id).await?;
            Ok(None)
        }
    }
}

/// Removes a user's TOTP enrollment and every recovery code with it.
async fn discard_enrollment(
    connection: &mut AsyncPgConnection,
    user_id: Uuid,
) -> Result<(), diesel::result::Error> {
    diesel::delete(user_mfa::table.find(user_id))
        .execute(connection)
        .await?;
    diesel::delete(user_recovery_codes::table.filter(user_recovery_codes::user_id.eq(user_id)))
        .execute(connection)
        .await?;

    Ok(())
}

/// Replaces the user's recovery codes, returning the new plaintext set.
async fn replace_recovery_codes(
    connection: &mut AsyncPgConnection,
    user_id: Uuid,
) -> Result<Vec<String>, diesel::result::Error> {
    diesel::delete(user_recovery_codes::table.filter(user_recovery_codes::user_id.eq(user_id)))
        .execute(connection)
        .await?;

    let mut plaintext = Vec::with_capacity(RECOVERY_CODE_COUNT);
    for _index in 0..RECOVERY_CODE_COUNT {
        let mut bytes = [0u8; 5];
        getrandom::fill(&mut bytes).expect("the OS random source must be available");
        let raw = BASE32_NOPAD.encode(&bytes);
        let code_hash = token::hash(&raw);

        diesel::insert_into(user_recovery_codes::table)
            .values((
                user_recovery_codes::user_id.eq(user_id),
                user_recovery_codes::code_hash.eq(&code_hash),
            ))
            .execute(connection)
            .await?;

        // Present as XXXX-XXXX for humans; verification strips the dash.
        plaintext.push(format!("{}-{}", &raw[0..4], &raw[4..8]));
    }

    Ok(plaintext)
}

fn issuer(state: &AuthState) -> String {
    // The app_url host names the account in authenticator apps.
    state
        .app_url
        .split("://")
        .nth(1)
        .and_then(|rest| rest.split([':', '/']).next())
        .filter(|host| !host.is_empty())
        .unwrap_or("Anubis")
        .to_owned()
}

fn unix_now() -> u64 {
    // Time since the epoch never goes negative on a sane clock.
    u64::try_from(Utc::now().timestamp()).unwrap_or_default()
}

fn log_internal(error: impl std::fmt::Display) -> ApiError {
    tracing::error!(
        error.message = %error,
        "mfa request failed: {{error.message}}",
    );
    ApiError::internal()
}
