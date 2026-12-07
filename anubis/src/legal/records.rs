//! The acceptance and cookie consent records, and the validation in front of them.
//!
//! Both tables are append-only evidence: this module only ever inserts. An
//! acceptance is validated against the catalog before anything is written, so
//! a row always names a document the application publishes, at the version it
//! publishes now. Recording one also moves the account's
//! `users.accepted_legal_versions` projection in the same transaction, which
//! is what lifts the gate.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use diesel::prelude::*;
use diesel::{PgJsonbExpressionMethods, QueryResult};
use diesel_async::{AsyncPgConnection, RunQueryDsl};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::documents::{Document, DocumentSet};
use super::gate::{LEGAL_ACCEPTANCE_REQUIRED, LEGAL_VERSION_OUTDATED};
use crate::audit;
use crate::auth::User;
use crate::http::ApiError;
use crate::schema::{cookie_consents, legal_acceptances, users};
use crate::server::origin::ClientOrigin;

/// How an acceptance was given.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcceptanceSource {
    /// With the registration that created the account.
    SignUp,
    /// From the acceptance modal: a first acceptance by an account created
    /// without a sign-up form, or the acceptance of a new version.
    Prompt,
}

impl AcceptanceSource {
    /// The value stored in `legal_acceptances.source`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SignUp => "sign_up",
            Self::Prompt => "prompt",
        }
    }
}

/// One acceptance as a browser sends it: a document, and the version it showed.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct AcceptanceInput {
    /// The document's key in `config/legal.yml`.
    pub document: String,
    /// The version the person was shown. Compared as an instant.
    pub version: DateTime<Utc>,
    /// When the person acted, by the browser's clock.
    pub accepted_at: DateTime<Utc>,
}

/// An acceptance checked against the catalog: a real document, at its current version.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Acceptance<'a> {
    document: &'a Document,
    accepted_at: DateTime<Utc>,
}

/// Checks a browser's acceptances against the catalog, refusing all of them on
/// the first one that cannot be recorded.
///
/// # Errors
/// Answers `400` for a document the catalog does not hold or one named twice,
/// and `409` with [`LEGAL_VERSION_OUTDATED`] for a version that is not the
/// one in force: recording it would claim the person agreed to a text they
/// never saw.
pub(crate) fn validate<'a>(
    documents: &'a DocumentSet,
    inputs: &[AcceptanceInput],
) -> Result<Vec<Acceptance<'a>>, ApiError> {
    let mut seen = BTreeSet::new();
    let mut accepted = Vec::with_capacity(inputs.len());

    for input in inputs {
        let Some(document) = documents.find(&input.document) else {
            return Err(ApiError::validation(format!(
                "There is no legal document named {:?}.",
                input.document
            )));
        };
        if !seen.insert(document.key()) {
            return Err(ApiError::validation(format!(
                "{} is named twice in one request.",
                document.title()
            )));
        }
        if input.version != document.version() {
            return Err(ApiError::conflict(format!(
                "A newer version of the {} has been published. Reload to read it.",
                document.title()
            ))
            .with_code(LEGAL_VERSION_OUTDATED));
        }
        accepted.push(Acceptance {
            document,
            accepted_at: input.accepted_at,
        });
    }
    Ok(accepted)
}

/// Refuses a registration that does not accept every document requiring it.
///
/// # Errors
/// Answers `400` with [`LEGAL_ACCEPTANCE_REQUIRED`] naming the first document
/// the registration left out.
pub(crate) fn require_every_document(
    documents: &DocumentSet,
    accepted: &[Acceptance<'_>],
) -> Result<(), ApiError> {
    let covered: BTreeSet<&str> = accepted
        .iter()
        .map(|acceptance| acceptance.document.key())
        .collect();
    let missing = documents
        .documents()
        .iter()
        .find(|document| document.requires_acceptance() && !covered.contains(document.key()));

    match missing {
        None => Ok(()),
        Some(document) => Err(ApiError::validation(format!(
            "Accept the {} to create an account.",
            document.title()
        ))
        .with_code(LEGAL_ACCEPTANCE_REQUIRED)),
    }
}

#[derive(Insertable)]
#[diesel(table_name = legal_acceptances)]
struct NewAcceptance<'a> {
    user_id: Uuid,
    email: &'a str,
    document: &'a str,
    document_version: DateTime<Utc>,
    source: &'a str,
    accepted_at: DateTime<Utc>,
    ip_address: Option<String>,
    user_agent: Option<&'a str>,
}

/// Writes the acceptance rows, moves the account's projection, and audits each.
///
/// Runs on the caller's connection, so it belongs inside the transaction of
/// the act it records: the registration that creates the account, or the
/// request that accepts. Nothing here can refuse; [`validate`] already did.
///
/// # Errors
/// Returns the database error, for the caller's transaction to roll back.
pub(crate) async fn record(
    connection: &mut AsyncPgConnection,
    context: &audit::Context,
    user: &User,
    accepted: &[Acceptance<'_>],
    source: AcceptanceSource,
) -> QueryResult<()> {
    if accepted.is_empty() {
        return Ok(());
    }

    let origin = context.origin();
    let ip_address = origin
        .and_then(|origin| origin.address)
        .map(|address| address.to_string());
    let user_agent = origin.and_then(|origin| origin.user_agent.as_deref());

    let rows: Vec<NewAcceptance<'_>> = accepted
        .iter()
        .map(|acceptance| NewAcceptance {
            user_id: user.id,
            email: &user.email,
            document: acceptance.document.key(),
            document_version: acceptance.document.version(),
            source: source.as_str(),
            accepted_at: acceptance.accepted_at,
            ip_address: ip_address.clone(),
            user_agent,
        })
        .collect();
    diesel::insert_into(legal_acceptances::table)
        .values(&rows)
        .execute(connection)
        .await?;

    // Merged in SQL rather than written whole from the user row this request
    // read, so two acceptances racing for one account both land.
    let mut patch = serde_json::Map::new();
    for acceptance in accepted {
        patch.insert(
            acceptance.document.key().to_owned(),
            serde_json::Value::String(acceptance.document.version().to_rfc3339()),
        );
    }
    diesel::update(users::table.find(user.id))
        .set(
            users::accepted_legal_versions
                .eq(users::accepted_legal_versions.concat(serde_json::Value::Object(patch))),
        )
        .execute(connection)
        .await?;

    let actor = context.by(user);
    for acceptance in accepted {
        let previous = user
            .accepted_legal_versions
            .get(acceptance.document.key())
            .cloned()
            .unwrap_or(serde_json::Value::Null);
        audit::record(
            connection,
            &actor,
            &audit::Event::new(audit::LEGAL_DOCUMENT_ACCEPTED, "LegalDocument")
                .label(acceptance.document.title())
                .changes(audit::Changes::new().field(
                    "version",
                    previous,
                    acceptance.document.version().to_rfc3339(),
                )),
        )
        .await?;
    }
    Ok(())
}

/// What a cookie consent decision was.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CookieDecision {
    /// Every category on.
    AcceptAll,
    /// Every category off.
    RejectAll,
    /// The person chose category by category.
    Custom,
}

impl CookieDecision {
    /// The value stored in `cookie_consents.decision`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AcceptAll => "accept_all",
            Self::RejectAll => "reject_all",
            Self::Custom => "custom",
        }
    }
}

/// A cookie consent decision as a browser sends it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct CookieConsentInput {
    /// Accept all, reject all, or category by category.
    pub decision: CookieDecision,
    /// One boolean per category; a listed category left out reads as `false`.
    #[serde(default)]
    pub categories: BTreeMap<String, bool>,
    /// The cookie policy version the banner was showing.
    pub policy_version: DateTime<Utc>,
    /// When the person chose, by the browser's clock.
    pub decided_at: DateTime<Utc>,
}

#[derive(Insertable)]
#[diesel(table_name = cookie_consents)]
struct NewCookieConsent<'a> {
    user_id: Uuid,
    email: &'a str,
    decision: &'a str,
    categories: serde_json::Value,
    policy_version: DateTime<Utc>,
    decided_at: DateTime<Utc>,
    ip_address: Option<String>,
    user_agent: Option<&'a str>,
}

/// A recorded cookie consent decision, as the API answers it.
#[derive(Debug, Clone, Serialize, Queryable, Selectable)]
#[diesel(table_name = cookie_consents)]
#[diesel(check_for_backend(diesel::pg::Pg))]
pub struct RecordedConsent {
    /// The row's id.
    pub id: Uuid,
    /// When the server recorded it.
    pub created_at: DateTime<Utc>,
}

/// Checks a decision against the catalog and writes it, tied to the account.
///
/// The categories are normalized to the catalog's full list: an "accept all"
/// is every category on and a "reject all" every one off, whatever the
/// browser sent beside it, so the row states the decision rather than echoing
/// a payload.
///
/// # Errors
/// Answers `404` when the application asks for no cookie consent, and `400`
/// for a category the catalog does not list or a policy version later than
/// the one in force.
pub(crate) async fn record_cookie_consent(
    connection: &mut AsyncPgConnection,
    documents: &DocumentSet,
    origin: Option<&ClientOrigin>,
    user: &User,
    input: &CookieConsentInput,
) -> Result<RecordedConsent, ApiError> {
    let Some(cookies) = documents.cookies() else {
        return Err(ApiError::not_found());
    };
    if let Some(unknown) = input
        .categories
        .keys()
        .find(|category| !cookies.categories().contains(category))
    {
        return Err(ApiError::validation(format!(
            "There is no cookie category named {unknown:?}."
        )));
    }
    let policy_version = documents
        .find(cookies.policy())
        .map(Document::version)
        .expect("validated at load: the cookie policy names a document");
    if input.policy_version > policy_version {
        return Err(ApiError::validation(
            "That cookie policy version has not been published.",
        ));
    }

    let mut categories = serde_json::Map::new();
    for category in cookies.categories() {
        let allowed = match input.decision {
            CookieDecision::AcceptAll => true,
            CookieDecision::RejectAll => false,
            CookieDecision::Custom => input.categories.get(category).copied().unwrap_or(false),
        };
        categories.insert(category.clone(), serde_json::Value::Bool(allowed));
    }

    diesel::insert_into(cookie_consents::table)
        .values(NewCookieConsent {
            user_id: user.id,
            email: &user.email,
            decision: input.decision.as_str(),
            categories: serde_json::Value::Object(categories),
            policy_version: input.policy_version,
            decided_at: input.decided_at,
            ip_address: origin
                .and_then(|origin| origin.address)
                .map(|address| address.to_string()),
            user_agent: origin.and_then(|origin| origin.user_agent.as_deref()),
        })
        .returning(RecordedConsent::as_returning())
        .get_result(connection)
        .await
        .map_err(|error| {
            tracing::error!(
                error.message = %error,
                "recording a cookie consent failed: {{error.message}}",
            );
            ApiError::internal()
        })
}

#[cfg(test)]
mod tests {
    use chrono::{TimeZone, Utc};

    use super::{AcceptanceInput, require_every_document, validate};
    use crate::legal::DocumentSet;

    const CATALOG: &str = "
documents:
  - key: terms_and_conditions
    title: Terms and Conditions
    slug: terms-and-conditions
    summary: The agreement.
    version: 2026-12-07T21:05:00Z
    requires_acceptance: true
  - key: privacy_notice
    title: Privacy Notice
    slug: privacy-notice
    summary: The notice.
    version: 2026-12-07T21:05:00Z
    requires_acceptance: true
  - key: cookie_policy
    title: Cookie Policy
    slug: cookie-policy
    summary: The policy.
    version: 2026-12-07T21:05:00Z
";

    fn input(document: &str, version_hour: u32) -> AcceptanceInput {
        AcceptanceInput {
            document: document.to_owned(),
            version: Utc
                .with_ymd_and_hms(2026, 12, 7, version_hour, 5, 0)
                .unwrap(),
            accepted_at: Utc::now(),
        }
    }

    #[test]
    fn a_current_version_of_a_published_document_validates() {
        let documents = DocumentSet::from_yaml(CATALOG).expect("the catalog must parse");
        let accepted = validate(&documents, &[input("terms_and_conditions", 21)])
            .expect("the current version is accepted");

        assert_eq!(accepted.len(), 1);
    }

    #[test]
    fn an_old_version_or_an_unknown_document_is_refused() {
        let documents = DocumentSet::from_yaml(CATALOG).expect("the catalog must parse");

        let outdated = validate(&documents, &[input("terms_and_conditions", 9)])
            .expect_err("a version that is not in force is never recorded");
        assert_eq!(outdated.status(), axum::http::StatusCode::CONFLICT);

        let unknown = validate(&documents, &[input("refund_policy", 21)])
            .expect_err("a document the catalog does not hold is refused");
        assert_eq!(unknown.status(), axum::http::StatusCode::BAD_REQUEST);

        let twice = validate(
            &documents,
            &[input("privacy_notice", 21), input("privacy_notice", 21)],
        )
        .expect_err("one document named twice is refused");
        assert_eq!(twice.status(), axum::http::StatusCode::BAD_REQUEST);
    }

    #[test]
    fn a_registration_must_cover_every_document_requiring_acceptance() {
        let documents = DocumentSet::from_yaml(CATALOG).expect("the catalog must parse");

        let partial = validate(&documents, &[input("terms_and_conditions", 21)]).expect("valid");
        let refused = require_every_document(&documents, &partial)
            .expect_err("the privacy notice was left out");
        assert_eq!(refused.status(), axum::http::StatusCode::BAD_REQUEST);

        let complete = validate(
            &documents,
            &[
                input("terms_and_conditions", 21),
                input("privacy_notice", 21),
            ],
        )
        .expect("valid");
        require_every_document(&documents, &complete)
            .expect("the cookie policy needs no acceptance at sign-up");
    }
}
