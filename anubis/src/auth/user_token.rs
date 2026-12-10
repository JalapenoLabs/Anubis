//! Single-use tokens for email verification and password reset.
//!
//! Same discipline as sessions: the client gets a random 256-bit token, the
//! database stores only its SHA-256. Tokens are single-use (consumption
//! deletes the row atomically) and short-lived, with the lifetime chosen per
//! purpose. Issuing a new token replaces any outstanding one for the same
//! user and purpose.
//!
//! A token a person can be made to guess (a six-digit sign-in code, the MFA
//! challenge a second factor answers) is attempt-limited: one attempt is
//! claimed before anything is checked against it, in a single statement under
//! the row's lock ([`claim_attempt`], [`verify_short_code`]), so guesses sent
//! together are checked one at a time and never more than
//! [`MAX_TOKEN_ATTEMPTS`] of them.

use chrono::{DateTime, Duration, Utc};
use diesel::prelude::*;
use diesel_async::{AsyncPgConnection, RunQueryDsl};
use uuid::Uuid;

use crate::auth::token;
use crate::schema::user_tokens;

/// What a single-use token authorizes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TokenPurpose {
    /// Confirms the user controls their email address.
    EmailVerification,
    /// Authorizes setting a new password without knowing the old one.
    PasswordReset,
    /// Authorizes swapping to the new email carried in the payload.
    EmailChange,
    /// A pending second factor between password success and session issuance.
    MfaChallenge,
    /// A passwordless sign-in code delivered by email.
    EmailSignIn,
}

impl TokenPurpose {
    /// The value stored in the `purpose` column.
    fn as_str(self) -> &'static str {
        match self {
            Self::EmailVerification => "email_verification",
            Self::PasswordReset => "password_reset",
            Self::EmailChange => "email_change",
            Self::MfaChallenge => "mfa_challenge",
            Self::EmailSignIn => "email_sign_in",
        }
    }

    /// How long a token of this purpose stays valid.
    ///
    /// Verification links sit in inboxes, so they get days; reset and change
    /// links are requested and used immediately, so they get minutes.
    fn ttl(self) -> Duration {
        match self {
            Self::EmailVerification => Duration::days(3),
            Self::PasswordReset => Duration::minutes(30),
            Self::EmailChange => Duration::hours(1),
            Self::MfaChallenge => Duration::minutes(5),
            Self::EmailSignIn => Duration::minutes(10),
        }
    }
}

/// When the outstanding token of this purpose was issued, if one is.
///
/// Issuing replaces the previous token, so this is when the latest one went
/// out, which is what a resend cooldown measures from.
pub(crate) async fn issued_at(
    connection: &mut AsyncPgConnection,
    user_id: Uuid,
    purpose: TokenPurpose,
) -> Result<Option<DateTime<Utc>>, diesel::result::Error> {
    user_tokens::table
        .filter(user_tokens::user_id.eq(user_id))
        .filter(user_tokens::purpose.eq(purpose.as_str()))
        .select(diesel::dsl::max(user_tokens::created_at))
        .first(connection)
        .await
}

/// Failed attempts allowed against one attempt-limited token.
pub(crate) const MAX_TOKEN_ATTEMPTS: i32 = 5;

#[derive(Insertable)]
#[diesel(table_name = user_tokens)]
struct NewUserToken<'a> {
    user_id: Uuid,
    purpose: &'a str,
    token_hash: &'a str,
    expires_at: DateTime<Utc>,
    payload: Option<&'a str>,
}

/// Issues a token for `user_id`, replacing any outstanding one.
///
/// Returns the raw token for embedding in an email link.
pub(crate) async fn issue(
    connection: &mut AsyncPgConnection,
    user_id: Uuid,
    purpose: TokenPurpose,
) -> Result<String, diesel::result::Error> {
    issue_with_payload(connection, user_id, purpose, None).await
}

/// Issues a token carrying flow-specific data, replacing any outstanding one.
pub(crate) async fn issue_with_payload(
    connection: &mut AsyncPgConnection,
    user_id: Uuid,
    purpose: TokenPurpose,
    payload: Option<&str>,
) -> Result<String, diesel::result::Error> {
    diesel::delete(
        user_tokens::table
            .filter(user_tokens::user_id.eq(user_id))
            .filter(user_tokens::purpose.eq(purpose.as_str())),
    )
    .execute(connection)
    .await?;

    let raw_token = token::generate();
    let token_hash = token::hash(&raw_token);

    diesel::insert_into(user_tokens::table)
        .values(NewUserToken {
            user_id,
            purpose: purpose.as_str(),
            token_hash: &token_hash,
            expires_at: Utc::now() + purpose.ttl(),
            payload,
        })
        .execute(connection)
        .await?;

    Ok(raw_token)
}

/// Whether a token is live, without consuming it or charging an attempt.
///
/// For a long random token, where looking costs a guesser nothing: a reset
/// link checks its token before paying for an argon2 run, then consumes it
/// inside the transaction that uses it. An attempt-limited token is claimed
/// with [`claim_attempt`] instead, never looked at first.
pub(crate) async fn is_live(
    connection: &mut AsyncPgConnection,
    raw_token: &str,
    purpose: TokenPurpose,
) -> Result<bool, diesel::result::Error> {
    let token_hash = token::hash(raw_token);

    diesel::select(diesel::dsl::exists(
        user_tokens::table
            .filter(user_tokens::token_hash.eq(&token_hash))
            .filter(user_tokens::purpose.eq(purpose.as_str()))
            .filter(user_tokens::expires_at.gt(Utc::now()))
            .filter(user_tokens::attempts.lt(MAX_TOKEN_ATTEMPTS)),
    ))
    .get_result(connection)
    .await
}

/// A live token one attempt has been claimed against.
pub(crate) struct ClaimedToken {
    pub id: Uuid,
    pub user_id: Uuid,
    pub payload: Option<String>,
    /// Attempts spent on it, the one just claimed included.
    attempts: i32,
}

/// Claims one attempt against an attempt-limited token, before anything is
/// checked against it.
///
/// One conditional statement spends the attempt and reads the row, so the
/// count is decided where the guess is: under the row's lock, concurrent
/// guesses queue on it, and each re-reads the count the one before it left
/// and finds no row once the last attempt is spent. No more than
/// [`MAX_TOKEN_ATTEMPTS`] guesses are ever checked against one token, however
/// many arrive at once. Answers `None` for an unknown, expired, spent, or
/// wrong-purpose token.
///
/// The attempt is the caller's transaction's: a check that succeeds deletes
/// the token ([`delete_by_id`]), one that fails calls [`settle_failure`], and
/// a transaction that fails for its own reasons gives the attempt back.
pub(crate) async fn claim_attempt(
    connection: &mut AsyncPgConnection,
    raw_token: &str,
    purpose: TokenPurpose,
) -> Result<Option<ClaimedToken>, diesel::result::Error> {
    let token_hash = token::hash(raw_token);

    let claimed: Option<(Uuid, Uuid, Option<String>, i32)> = diesel::update(
        user_tokens::table
            .filter(user_tokens::token_hash.eq(&token_hash))
            .filter(user_tokens::purpose.eq(purpose.as_str()))
            .filter(user_tokens::expires_at.gt(Utc::now()))
            .filter(user_tokens::attempts.lt(MAX_TOKEN_ATTEMPTS)),
    )
    .set(user_tokens::attempts.eq(user_tokens::attempts + 1))
    .returning((
        user_tokens::id,
        user_tokens::user_id,
        user_tokens::payload,
        user_tokens::attempts,
    ))
    .get_result(connection)
    .await
    .optional()?;

    Ok(
        claimed.map(|(id, user_id, payload, attempts)| ClaimedToken {
            id,
            user_id,
            payload,
            attempts,
        }),
    )
}

/// Settles a claimed attempt whose check failed: the token dies with its last.
///
/// The attempt is already counted, by [`claim_attempt`]; a token whose last
/// attempt it was can never be claimed again, so it is deleted rather than
/// left for the expiry to sweep.
pub(crate) async fn settle_failure(
    connection: &mut AsyncPgConnection,
    claimed: &ClaimedToken,
) -> Result<(), diesel::result::Error> {
    if claimed.attempts >= MAX_TOKEN_ATTEMPTS {
        delete_by_id(connection, claimed.id).await?;
    }
    Ok(())
}

/// Deletes a token by id after its flow succeeds.
pub(crate) async fn delete_by_id(
    connection: &mut AsyncPgConnection,
    token_id: Uuid,
) -> Result<(), diesel::result::Error> {
    diesel::delete(user_tokens::table.find(token_id))
        .execute(connection)
        .await?;

    Ok(())
}

/// Issues a 6-digit code for a user, replacing any outstanding one.
///
/// Short codes are guessable, so they are looked up by user (not by code),
/// attempt-limited, and short-lived per the purpose's lifetime.
pub(crate) async fn issue_short_code(
    connection: &mut AsyncPgConnection,
    user_id: Uuid,
    purpose: TokenPurpose,
) -> Result<String, diesel::result::Error> {
    diesel::delete(
        user_tokens::table
            .filter(user_tokens::user_id.eq(user_id))
            .filter(user_tokens::purpose.eq(purpose.as_str())),
    )
    .execute(connection)
    .await?;

    let code = generate_short_code();
    let token_hash = token::hash(&code);

    diesel::insert_into(user_tokens::table)
        .values(NewUserToken {
            user_id,
            purpose: purpose.as_str(),
            token_hash: &token_hash,
            expires_at: Utc::now() + purpose.ttl(),
            payload: None,
        })
        .execute(connection)
        .await?;

    Ok(code)
}

/// Verifies a user's short code: deletes it on success, counts every attempt.
///
/// Returns `true` only for a live, attempt-eligible, matching code. The
/// attempt is claimed before the code is compared, in one statement under the
/// row's lock (as [`claim_attempt`] does for a token looked up by itself), so
/// guesses sent together are compared one at a time and never past
/// [`MAX_TOKEN_ATTEMPTS`]. The attempt belongs to the caller's transaction.
pub(crate) async fn verify_short_code(
    connection: &mut AsyncPgConnection,
    user_id: Uuid,
    purpose: TokenPurpose,
    submitted: &str,
) -> Result<bool, diesel::result::Error> {
    let claimed: Option<(Uuid, String, i32)> = diesel::update(
        user_tokens::table
            .filter(user_tokens::user_id.eq(user_id))
            .filter(user_tokens::purpose.eq(purpose.as_str()))
            .filter(user_tokens::expires_at.gt(Utc::now()))
            .filter(user_tokens::attempts.lt(MAX_TOKEN_ATTEMPTS)),
    )
    .set(user_tokens::attempts.eq(user_tokens::attempts + 1))
    .returning((
        user_tokens::id,
        user_tokens::token_hash,
        user_tokens::attempts,
    ))
    .get_result(connection)
    .await
    .optional()?;

    let Some((token_id, stored_hash, attempts)) = claimed else {
        return Ok(false);
    };

    if token::hash(submitted.trim()) == stored_hash {
        delete_by_id(connection, token_id).await?;
        return Ok(true);
    }
    if attempts >= MAX_TOKEN_ATTEMPTS {
        delete_by_id(connection, token_id).await?;
    }
    Ok(false)
}

/// A uniformly random 6-digit code, rejection-sampled to avoid modulo bias.
fn generate_short_code() -> String {
    // Largest multiple of 1_000_000 that fits in u32; values above it would
    // bias the low buckets.
    const REJECTION_THRESHOLD: u32 = 4_294_000_000;

    loop {
        let mut bytes = [0u8; 4];
        getrandom::fill(&mut bytes).expect("the OS random source must be available");
        let value = u32::from_be_bytes(bytes);
        if value < REJECTION_THRESHOLD {
            return format!("{:06}", value % 1_000_000);
        }
    }
}

/// Consumes a raw token, returning the user it belonged to and its payload.
///
/// Consumption deletes the row in the same statement that matches it, so a
/// token can never be used twice. Returns `None` for unknown, expired, or
/// wrong-purpose tokens.
pub(crate) async fn consume(
    connection: &mut AsyncPgConnection,
    raw_token: &str,
    purpose: TokenPurpose,
) -> Result<Option<(Uuid, Option<String>)>, diesel::result::Error> {
    let token_hash = token::hash(raw_token);

    diesel::delete(
        user_tokens::table
            .filter(user_tokens::token_hash.eq(&token_hash))
            .filter(user_tokens::purpose.eq(purpose.as_str()))
            .filter(user_tokens::expires_at.gt(Utc::now())),
    )
    .returning((user_tokens::user_id, user_tokens::payload))
    .get_result(connection)
    .await
    .optional()
}
