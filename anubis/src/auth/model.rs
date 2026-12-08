//! The framework-owned user account model.

use std::fmt::{self, Formatter};

use chrono::{DateTime, Utc};
use diesel::QueryResult;
use diesel::prelude::{Insertable, Queryable, Selectable};
use diesel_async::AsyncPgConnection;
use serde::Serialize;
use uuid::Uuid;

use crate::auth::avatar;
use crate::schema::users;

/// A registered user account.
///
/// The password hash stays crate-private and is redacted from `Debug`; expose
/// users over HTTP via [`UserResponse`].
#[derive(Clone, Queryable, Selectable)]
#[diesel(table_name = users)]
#[diesel(check_for_backend(diesel::pg::Pg))]
pub struct User {
    /// Primary key.
    pub id: Uuid,
    /// Normalized (trimmed, lowercased) email address.
    pub email: String,
    /// The argon2id PHC hash of the user's password.
    pub(crate) password_hash: String,
    /// When the account was created.
    pub created_at: DateTime<Utc>,
    /// When the account was last updated.
    pub updated_at: DateTime<Utc>,
    /// When the user confirmed control of their email address, if ever.
    pub email_verified_at: Option<DateTime<Utc>>,
    /// Given name, when the user has provided one.
    pub first_name: Option<String>,
    /// Family name, when the user has provided one.
    pub last_name: Option<String>,
    /// IANA time zone name; defaults to UTC.
    pub time_zone: String,
    /// BCP 47 locale tag; defaults to en-US.
    pub locale: String,
    /// Role keys held at the platform tier, empty for everyone but an operator.
    ///
    /// The platform has no roster to join through, so the grant lives on the
    /// account. See [`crate::guard::PlatformMember`].
    pub platform_roles: Vec<String>,
    /// Whether the account must choose a new password before anything else.
    ///
    /// Set by an operator's temporary password, cleared by the first password
    /// the account chooses. While it holds, [`crate::auth::CurrentUser`]
    /// refuses the account everywhere but the routes that change a password.
    pub password_change_required: bool,
    /// The generation of sessions the account accepts, read with every other
    /// column, so a session is stamped with the generation its credentials
    /// were checked under. See [`crate::auth::session`].
    pub(crate) session_generation: i64,
    /// The newest version of each legal document the account accepted.
    ///
    /// A JSON object from document key to RFC 3339 version, written beside the
    /// acceptance rows and read by the legal gate on every request. See
    /// [`crate::legal`].
    pub accepted_legal_versions: serde_json::Value,
}

impl fmt::Debug for User {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("User")
            .field("id", &self.id)
            .field("email", &self.email)
            .field("password_hash", &"...")
            .field("created_at", &self.created_at)
            .field("updated_at", &self.updated_at)
            .field("email_verified_at", &self.email_verified_at)
            .field("first_name", &self.first_name)
            .field("last_name", &self.last_name)
            .field("time_zone", &self.time_zone)
            .field("locale", &self.locale)
            .field("platform_roles", &self.platform_roles)
            .field("password_change_required", &self.password_change_required)
            .field("session_generation", &self.session_generation)
            .field("accepted_legal_versions", &self.accepted_legal_versions)
            .finish()
    }
}

/// Insertable row for creating a user account.
#[derive(Insertable)]
#[diesel(table_name = users)]
pub(crate) struct NewUser<'a> {
    pub email: &'a str,
    pub password_hash: &'a str,
    /// `None` inserts the column default, `UTC`.
    pub time_zone: Option<&'a str>,
    /// `None` inserts the column default, `en-US`.
    pub locale: Option<&'a str>,
}

/// The user shape serialized in HTTP responses.
#[derive(Debug, Clone, Serialize)]
pub struct UserResponse {
    /// Primary key.
    pub id: Uuid,
    /// Normalized email address.
    pub email: String,
    /// Whether the user has confirmed control of their email address.
    pub email_verified: bool,
    /// Given name, when provided.
    pub first_name: Option<String>,
    /// Family name, when provided.
    pub last_name: Option<String>,
    /// IANA time zone name.
    pub time_zone: String,
    /// BCP 47 locale tag.
    pub locale: String,
    /// Role keys the account holds at the platform tier, empty for most.
    ///
    /// The SPA draws the operator surfaces from this with the generated
    /// `can` helper, exactly as it draws a team's from a membership's roles.
    pub platform_roles: Vec<String>,
    /// Whether the account must choose a new password before anything else.
    ///
    /// True after an operator set a temporary password. Every authenticated
    /// route but this one, changing the password, and signing out answers
    /// `403` with the code [`crate::auth::PASSWORD_CHANGE_REQUIRED`] until the
    /// account sets a password of its own, so the SPA reads this to send the
    /// person to the screen that does.
    pub password_change_required: bool,
    /// When the account was created.
    pub created_at: DateTime<Utc>,
    /// Version of the stored avatar; `None` when the account has none.
    ///
    /// Consumers render `/users/{id}/avatar?v={avatar_version}`.
    pub avatar_version: Option<String>,
    /// The legal documents the account must accept before anything else.
    ///
    /// Filled by `GET /auth/me`, which is how the SPA learns to open the
    /// acceptance modal; empty in every other response, and always empty for
    /// an application without `config/legal.yml`. While it is not, every
    /// authenticated route the legal gate covers answers `403` with the code
    /// [`crate::legal::LEGAL_ACCEPTANCE_REQUIRED`]. See `docs/legal.md`.
    pub pending_legal_documents: Vec<crate::legal::PendingDocument>,
}

impl UserResponse {
    /// Builds the response shape from a user and their avatar version.
    ///
    /// Prefer [`UserResponse::load`], which reads the version for you; this is
    /// for callers that already know it.
    #[must_use]
    pub fn new(user: &User, avatar_version: Option<String>) -> Self {
        Self {
            id: user.id,
            email: user.email.clone(),
            email_verified: user.email_verified_at.is_some(),
            first_name: user.first_name.clone(),
            last_name: user.last_name.clone(),
            time_zone: user.time_zone.clone(),
            locale: user.locale.clone(),
            platform_roles: user.platform_roles.clone(),
            password_change_required: user.password_change_required,
            created_at: user.created_at,
            avatar_version,
            pending_legal_documents: Vec::new(),
        }
    }

    /// Builds the response shape, reading the user's current avatar version.
    ///
    /// The version changes whenever the picture does, so every screen holding
    /// this payload requests a URL nothing has cached and shows a fresh upload
    /// at once, while the image itself stays cacheable for a year.
    ///
    /// # Errors
    /// Returns the database error when the avatar lookup fails.
    pub async fn load(connection: &mut AsyncPgConnection, user: &User) -> QueryResult<Self> {
        let avatar_version = avatar::stored_version(connection, user.id).await?;
        Ok(Self::new(user, avatar_version))
    }
}

#[cfg(test)]
mod tests {
    use chrono::Utc;
    use uuid::Uuid;

    use super::{User, UserResponse};

    fn sample_user() -> User {
        User {
            id: Uuid::new_v4(),
            email: "sample@example.com".to_owned(),
            password_hash: "$argon2id$super-secret-hash".to_owned(),
            created_at: Utc::now(),
            updated_at: Utc::now(),
            email_verified_at: None,
            first_name: Some("Sample".to_owned()),
            last_name: None,
            time_zone: "UTC".to_owned(),
            locale: "en-US".to_owned(),
            platform_roles: Vec::new(),
            password_change_required: false,
            session_generation: 0,
            accepted_legal_versions: serde_json::json!({}),
        }
    }

    #[test]
    fn debug_output_never_leaks_the_password_hash() {
        let user = sample_user();
        let rendered = format!("{user:?}");

        assert!(rendered.contains("sample@example.com"), "got: {rendered}");
        assert!(!rendered.contains("super-secret-hash"), "got: {rendered}");
    }

    #[test]
    fn responses_never_carry_the_password_hash() {
        let user = sample_user();
        let response = UserResponse::new(&user, None);

        let rendered = serde_json::to_string(&response).expect("serialization must succeed");
        assert!(rendered.contains("sample@example.com"), "got: {rendered}");
        assert!(!rendered.contains("super-secret-hash"), "got: {rendered}");
        assert!(!rendered.contains("password_hash"), "got: {rendered}");
        assert!(!rendered.contains("argon2"), "got: {rendered}");
    }

    #[test]
    fn responses_carry_the_avatar_version_consumers_bust_on() {
        let user = sample_user();
        let response = UserResponse::new(&user, Some("WFy7Qm1s3TkPq0aZ".to_owned()));

        let rendered = serde_json::to_string(&response).expect("serialization must succeed");
        assert!(
            rendered.contains(r#""avatar_version":"WFy7Qm1s3TkPq0aZ""#),
            "got: {rendered}"
        );
    }
}
