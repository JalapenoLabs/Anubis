//! The gate that holds a signed-in account until it accepts the current versions.
//!
//! [`layer`] puts the catalog on every request, and the extractors that
//! resolve an account ([`crate::auth::CurrentUser`] and the connected client's
//! [`crate::oauth_server::Bearer`]) call [`refuse_pending_documents`] beside
//! the temporary-password check. The rule therefore holds for every guard,
//! the realtime stream, every tool a connected client runs, and every route
//! an application writes after today, with nothing to remember per route.
//!
//! The layer is the switch. An application that mounts none has no catalog on
//! its requests, and the gate admits everyone, which is what keeps an
//! application without `config/legal.yml` exactly as it was.
//!
//! The routes an account needs while the gate holds it take
//! [`crate::auth::SignedIn`] instead: reading itself, signing out, changing
//! its password, accepting, recording a cookie decision, and deleting itself.

use std::sync::Arc;

use axum::Extension;
use axum::extract::FromRequestParts;
use axum::http::{Extensions, request::Parts};
use chrono::SecondsFormat;
use serde::Serialize;

use super::documents::DocumentSet;
use crate::auth::User;
use crate::http::ApiError;

/// The code a `403` carries while the account has a document to accept.
///
/// Stable, because a client branches on it: the SPA answers it by refreshing
/// the current user, whose pending documents open the acceptance modal.
pub const LEGAL_ACCEPTANCE_REQUIRED: &str = "legal_acceptance_required";

/// The code a `409` carries when an acceptance names a version not in force.
///
/// The browser opened before a new version was published; it reloads the
/// catalog and shows the person the text they are now being asked to accept.
pub const LEGAL_VERSION_OUTDATED: &str = "legal_version_outdated";

/// Puts the catalog on every request, switching the gate on.
///
/// Layer it over the whole application, beside [`crate::guard::layer`]:
///
/// ```ignore
/// let documents = DocumentSet::from_yaml(LEGAL_YML).expect("config/legal.yml is invalid");
/// let app = Router::new()
///     // ...every router...
///     .layer(anubis::guard::layer(pool.clone(), roles))
///     .layer(anubis::legal::layer(documents.clone()));
/// ```
#[must_use]
pub fn layer(documents: DocumentSet) -> Extension<Arc<DocumentSet>> {
    Extension(Arc::new(documents))
}

/// Refuses an account that has a document to accept, when the gate is on.
///
/// # Errors
/// Returns a `403` carrying [`LEGAL_ACCEPTANCE_REQUIRED`] when the request
/// carries a catalog and the account has not accepted the current version of
/// every document that requires it.
pub(crate) fn refuse_pending_documents(
    extensions: &Extensions,
    user: &User,
) -> Result<(), ApiError> {
    let Some(documents) = extensions.get::<Arc<DocumentSet>>() else {
        return Ok(());
    };
    if documents.pending(&user.accepted_legal_versions).is_empty() {
        return Ok(());
    }

    tracing::debug!(
        user.id = %user.id,
        "refused {{user.id}} until it accepts the current legal documents",
    );
    Err(
        ApiError::forbidden("Accept the updated terms before you continue.")
            .with_code(LEGAL_ACCEPTANCE_REQUIRED),
    )
}

/// A document the account must accept, as `GET /auth/me` reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PendingDocument {
    /// The document's key, which an acceptance names.
    pub key: String,
    /// The title to show.
    pub title: String,
    /// Where it is read, under `/legal`.
    pub slug: String,
    /// The version to accept, which the acceptance sends back unchanged.
    pub version: String,
}

/// The catalog a request carries, or none when the gate is off.
///
/// Never fails to extract. Handlers that take part in the legal flow without
/// being held by it (registration, reading the account) take this to learn
/// whether the application publishes documents at all.
#[derive(Debug, Clone, Default)]
pub struct Catalog(pub Option<Arc<DocumentSet>>);

impl Catalog {
    /// The documents an account must accept before anything else, in catalog order.
    ///
    /// `accepted` is the account's `users.accepted_legal_versions`.
    #[must_use]
    pub fn pending(&self, accepted: &serde_json::Value) -> Vec<PendingDocument> {
        let Some(documents) = &self.0 else {
            return Vec::new();
        };
        documents
            .pending(accepted)
            .into_iter()
            .map(|document| PendingDocument {
                key: document.key().to_owned(),
                title: document.title().to_owned(),
                slug: document.slug().to_owned(),
                version: document
                    .version()
                    .to_rfc3339_opts(SecondsFormat::AutoSi, true),
            })
            .collect()
    }
}

impl<S> FromRequestParts<S> for Catalog
where
    S: Send + Sync,
{
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        Ok(Self(parts.extensions.get::<Arc<DocumentSet>>().cloned()))
    }
}
