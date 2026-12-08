//! The signed-in account's own legal endpoints: accept documents, record a cookie decision.
//!
//! [`router`] returns the routes an application mounts under `/account`,
//! beside the notification inbox. Both take [`SignedIn`] rather than
//! [`crate::auth::CurrentUser`], because they are how an account the gate
//! holds gets out of it, and the account itself is the whole authorization:
//! there is no tenant to guard and no `roles.yml` entry to grant.
//!
//! The catalog comes from the request, put there by [`super::layer`], so the
//! gate and these routes can never disagree about what is published. Without
//! the layer both answer `404`: the application publishes nothing.

use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::post;
use axum::{Extension, Json, Router, extract::State};
use diesel::prelude::*;
use diesel_async::{AsyncConnection, RunQueryDsl};
use serde::{Deserialize, Serialize};

use super::gate::{Catalog, PendingDocument};
use super::records::{
    self, AcceptanceInput, AcceptanceSource, CookieConsentInput, RecordedConsent,
};
use crate::audit;
use crate::auth::SignedIn;
use crate::db::DbPool;
use crate::http::ApiError;
use crate::schema::users;

/// Returns the legal routes.
///
/// Mount them where the application mounts its own account routes, and layer
/// [`super::layer`] over the whole application:
///
/// ```ignore
/// .nest("/account", anubis::legal::router(pool.clone()))
/// ```
pub fn router(pool: DbPool) -> Router {
    Router::new()
        .route("/legal/acceptances", post(accept))
        .route("/legal/cookie-consents", post(record_cookie_consent))
        .with_state(pool.clone())
        // SignedIn resolves its pool from request extensions, so the routes
        // authenticate whether or not the application layered one on top.
        .layer(Extension(pool))
}

#[derive(Deserialize)]
struct AcceptBody {
    acceptances: Vec<AcceptanceInput>,
}

#[derive(Serialize)]
struct PendingBody {
    /// What the account must still accept; empty once the gate is lifted.
    pending_legal_documents: Vec<PendingDocument>,
}

#[derive(Serialize)]
struct ConsentBody {
    consent: RecordedConsent,
}

/// Records the account's acceptance of the versions it was shown.
async fn accept(
    State(pool): State<DbPool>,
    SignedIn(user): SignedIn,
    Catalog(catalog): Catalog,
    context: audit::Context,
    Json(body): Json<AcceptBody>,
) -> Result<impl IntoResponse, ApiError> {
    let Some(documents) = catalog.clone() else {
        return Err(ApiError::not_found());
    };
    if body.acceptances.is_empty() {
        return Err(ApiError::validation(
            "Name at least one document to accept.",
        ));
    }
    let accepted = records::validate(&documents, &body.acceptances)?;

    let mut connection = pool.get().await.map_err(log_internal)?;
    connection
        .transaction::<_, diesel::result::Error, _>(async |transaction| {
            records::record(
                transaction,
                &context,
                &user,
                &accepted,
                AcceptanceSource::Prompt,
            )
            .await
        })
        .await
        .map_err(log_internal)?;

    // The projection as the transaction left it, read back rather than
    // recomputed, so a concurrent acceptance shows here too.
    let accepted_versions: serde_json::Value = users::table
        .find(user.id)
        .select(users::accepted_legal_versions)
        .first(&mut connection)
        .await
        .map_err(log_internal)?;
    Ok(Json(PendingBody {
        pending_legal_documents: Catalog(catalog).pending(&accepted_versions),
    }))
}

/// Ties a cookie consent decision the browser holds to the account.
async fn record_cookie_consent(
    State(pool): State<DbPool>,
    SignedIn(user): SignedIn,
    Catalog(catalog): Catalog,
    context: audit::Context,
    Json(body): Json<CookieConsentInput>,
) -> Result<impl IntoResponse, ApiError> {
    let Some(documents) = catalog else {
        return Err(ApiError::not_found());
    };

    let mut connection = pool.get().await.map_err(log_internal)?;
    let consent =
        records::record_cookie_consent(&mut connection, &documents, context.origin(), &user, &body)
            .await?;
    Ok((StatusCode::CREATED, Json(ConsentBody { consent })))
}

fn log_internal(error: impl std::fmt::Display) -> ApiError {
    tracing::error!(
        error.message = %error,
        "legal route failed: {{error.message}}",
    );
    ApiError::internal()
}
