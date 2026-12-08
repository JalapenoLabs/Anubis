//! Request extractors for authenticated handlers.
//!
//! [`CurrentUser`] is the extractor every authenticated handler takes, and it
//! is where a temporary password is enforced: an account an operator gave one
//! is refused with `403` and the code [`PASSWORD_CHANGE_REQUIRED`] until it
//! chooses its own. Putting the rule in the extractor rather than in handlers
//! is what makes it hold for routes nobody has written yet, the application's
//! included, and for every guard built on it ([`crate::guard::PlatformMember`]
//! and the tenant guards all resolve the user through it).
//!
//! The same extractor holds an account that has a legal document to accept,
//! when the application mounts [`crate::legal::layer`]: `403` with the code
//! [`crate::legal::LEGAL_ACCEPTANCE_REQUIRED`] until it accepts the version in
//! force. See `docs/legal.md`.
//!
//! [`SignedIn`] is the narrow exception, taken only by the routes an account
//! must reach to get out of either state: reading itself, changing its
//! password, accepting legal documents and recording a cookie decision, and
//! deleting itself. Signing out reads the cookie directly and needs neither.
//!
//! A connected client is held to the same rule: the resource side's
//! [`crate::oauth_server::Bearer`] refuses a flagged account through
//! [`refuse_temporary_password`], so a program the person connected before the
//! rescue cannot act for them while the account is still on the operator's
//! password.
//!
//! `CurrentUser` also admits a request an MCP tool dispatched through the
//! application's own routes, which carries a
//! [`crate::oauth_server::ConnectedClient`] in place of a session: that is how
//! a tool runs an existing route, guards and all, as the person its client
//! acts for. The extension is put there by the framework alone, never read
//! from anything a request carries. [`SignedIn`] does not admit it, so a
//! connected client can never change the person's password.
//!
//! A session that resolves records its account's id on the request span, as
//! the connected client's [`crate::oauth_server::Bearer`] does, so an error
//! report from later in the request names who it happened to. A dispatched
//! request needs no record of its own: it runs inside the tool call whose
//! bearer already made one.

use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use axum_extra::extract::CookieJar;
use tracing::Span;

use crate::auth::model::User;
use crate::auth::session::{self, Sessions};
use crate::db::DbPool;
use crate::http::ApiError;
use crate::oauth_server::ConnectedClient;
use crate::server::ENDUSER_ID_FIELD;

/// The code a `403` carries when the account must change its password first.
///
/// Stable, because a client branches on it: the SPA answers it by sending the
/// person to the change-password screen rather than showing the message.
pub const PASSWORD_CHANGE_REQUIRED: &str = "password_change_required";

/// Extracts the signed-in user from the session cookie, or rejects.
///
/// Handlers take `CurrentUser` as an argument to require authentication:
///
/// ```ignore
/// async fn profile(CurrentUser(user): CurrentUser) -> Json<UserResponse> { ... }
/// ```
///
/// Rejects with `401` when nobody is signed in, with `403` carrying the code
/// [`PASSWORD_CHANGE_REQUIRED`] when the account is signed in on a temporary
/// password, and with `403` carrying
/// [`crate::legal::LEGAL_ACCEPTANCE_REQUIRED`] when it has a legal document to
/// accept; see the module docs.
///
/// The extractor reads the connection pool from request extensions, which the
/// auth router provides for its own routes. Application routers using
/// `CurrentUser` add `.layer(Extension(pool.clone()))` the same way. The
/// session store comes from the extension [`crate::server::harden`] puts on
/// every request, so the configured store answers on every route; see
/// `docs/sessions.md`.
#[derive(Debug, Clone)]
pub struct CurrentUser(pub User);

impl<S> FromRequestParts<S> for CurrentUser
where
    S: Send + Sync,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        // A request an MCP tool dispatched in process carries the person its
        // connected client acts for, and no session; see the module docs.
        let user = match parts.extensions.get::<ConnectedClient>() {
            Some(connected) => connected.user().clone(),
            None => signed_in_user(parts).await?,
        };
        refuse_temporary_password(&user)?;
        crate::legal::refuse_pending_documents(&parts.extensions, &user)?;
        Ok(Self(user))
    }
}

/// Refuses an account that must replace its temporary password first.
///
/// The one statement of the rule, shared by every credential that resolves to
/// an account: the session's [`CurrentUser`] and the connected client's
/// [`crate::oauth_server::Bearer`]. Both answer the same `403` and the same
/// code, so a client branches on one value whichever way it signed in.
///
/// # Errors
/// Returns a `403` carrying [`PASSWORD_CHANGE_REQUIRED`] when the account is
/// on a temporary password.
pub(crate) fn refuse_temporary_password(user: &User) -> Result<(), ApiError> {
    if !user.password_change_required {
        return Ok(());
    }

    tracing::debug!(
        user.id = %user.id,
        "refused {{user.id}} until it replaces its temporary password",
    );
    Err(
        ApiError::forbidden("Choose a new password before you continue.")
            .with_code(PASSWORD_CHANGE_REQUIRED),
    )
}

/// Extracts the signed-in user, admitting one that must change its password.
///
/// Only the routes an account needs while a gate holds it take this: `GET
/// /auth/me`, so the SPA can see why; `POST /auth/change-password`, which
/// clears a temporary password; the legal routes, which lift the legal gate;
/// and `DELETE /auth/account`, so an account that will not accept new terms
/// can still leave. Everything else takes [`CurrentUser`], and a handler
/// reaching for this one is opting out of both rules on purpose.
#[derive(Debug, Clone)]
pub struct SignedIn(pub User);

impl<S> FromRequestParts<S> for SignedIn
where
    S: Send + Sync,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        signed_in_user(parts).await.map(Self)
    }
}

/// Resolves the session cookie to its account, or rejects with `401`.
async fn signed_in_user(parts: &Parts) -> Result<User, ApiError> {
    let Some(pool) = parts.extensions.get::<DbPool>().cloned() else {
        tracing::error!(
            "CurrentUser used on a router without a DbPool extension; \
             add .layer(Extension(pool.clone())) to the router",
        );
        return Err(ApiError::internal());
    };

    let jar = CookieJar::from_headers(&parts.headers);
    let Some(cookie) = jar.get(session::SESSION_COOKIE) else {
        return Err(not_signed_in());
    };

    let user = Sessions::for_request(parts)
        .find_user(&pool, cookie.value())
        .await
        .map_err(|error| {
            tracing::error!(
                error.message = %error,
                "session lookup failed: {{error.message}}",
            );
            ApiError::internal()
        })?;
    let user = user.ok_or_else(not_signed_in)?;

    // The request span names the account from here on, so a fault later in
    // the request says who it happened to: the id, never the address.
    Span::current().record(ENDUSER_ID_FIELD, tracing::field::display(user.id));
    Ok(user)
}

fn not_signed_in() -> ApiError {
    ApiError::unauthorized("You are not signed in.")
}
