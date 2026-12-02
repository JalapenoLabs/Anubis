//! This deployment as an OAuth 2.1 authorization server for third-party clients.
//!
//! [`crate::auth::oauth`] is the other direction: this application signing a
//! person in with Google. This module is how a person lets a program act for
//! them here. Its first customer is the Model Context Protocol: Claude Code,
//! Claude Desktop, and Codex discover this server from the MCP endpoint's
//! `401`, register or present a Client ID Metadata Document, send the person
//! through a consent screen, and come back with tokens bound to the endpoint.
//! [`crate::mcp`] is that endpoint. A program on a machine with no browser
//! takes the device grant instead ([`device`]): it shows a short code, and the
//! person enters it and consents from any browser.
//!
//! # Routes
//!
//! [`router`] mounts at the application's root, because the well-known paths
//! are fixed by RFC 8414 and RFC 9728:
//!
//! | Route | Effect |
//! |---|---|
//! | `GET /.well-known/oauth-authorization-server` | Authorization Server Metadata |
//! | `GET /.well-known/oauth-protected-resource` | Protected Resource Metadata of the default resource |
//! | `GET /.well-known/oauth-protected-resource/<path>` | Each resource's metadata (RFC 9728 section 3.1) |
//! | `POST /oauth/register` | Dynamic Client Registration, bounded; see [`client`] |
//! | `GET /oauth/authorize` | Start the authorization code flow |
//! | `POST /oauth/device_authorization` | Start the device grant; see [`device`] |
//! | `POST /oauth/device_verification` | The request a device's user code names (session) |
//! | `GET /oauth/requests/{id}` | What the consent screen asks (session) |
//! | `POST /oauth/requests/{id}` | The person's decision (session) |
//! | `POST /oauth/token` | Exchange a code or a device code, or rotate a refresh token |
//! | `POST /oauth/revoke` | RFC 7009 revocation |
//! | `GET /oauth/connections` | The account's connected clients (session) |
//! | `DELETE /oauth/connections/{id}` | Revoke one (session) |
//!
//! # What is fixed, and why
//!
//! - **Public clients only, and two ways to start.** The authorization code
//!   flow with PKCE `S256` for a program that can receive a redirect, which is
//!   all OAuth 2.1 and the MCP specification leave for one, and the device
//!   grant for a program that cannot. Each client declares which it uses.
//!   Every option not offered is one nobody can misuse.
//! - **Resources are declared, never configured.** `<APP_URL>/mcp` by
//!   default, and any further endpoint beneath it the application declares
//!   with its own scopes ([`ProtectedResource`]). The Protected Resource
//!   Metadata path, the challenge's URL, the `resource` every token is bound
//!   to, and the development proxy all derive from the declared path, so no
//!   two places have to agree on a setting. A token is bound to exactly one
//!   resource and refused at every other.
//! - **Opaque tokens, hashed at rest.** An access token is looked up on every
//!   request, which is what makes revocation immediate; nothing a client holds
//!   is stored in a form it could present.
//! - **Scopes are the application's.** [`Scopes`] is declared in Rust where the
//!   application composes its routers, and the framework hardcodes none.
//!
//! The design and the security posture live in `docs/oauth-server.md`.

mod authorize;
mod bearer;
mod client;
mod connected;
mod connections;
mod device;
mod document;
mod error;
mod grant;
mod metadata;
mod pkce;
mod redirect;
mod resource;
mod scope;
mod token;

use std::sync::Arc;

use axum::routing::{get, post};
use axum::{Extension, Router};
use diesel::QueryResult;
use diesel_async::AsyncPgConnection;
use uuid::Uuid;

use crate::auth::secret_box::SecretKey;
use crate::config::{AppConfig, Environment};
use crate::db::DbPool;
use crate::rate_limit::{Budget, RateLimiter};

#[doc(inline)]
pub use authorize::CONSENT_PATH;
#[doc(inline)]
pub use bearer::{Bearer, Challenge};
#[doc(inline)]
pub use connected::ConnectedClient;
#[doc(inline)]
pub use device::{DEVICE_PATH, DEVICE_RESULT_PARAM, USER_CODE_PARAM};
#[doc(inline)]
pub use resource::{ProtectedResource, RESOURCE_PATH};
#[doc(inline)]
pub use scope::{Scope, Scopes};

pub(crate) use grant::revoke_grants;
pub(crate) use resource::Protected;

/// The authorization server's configuration and shared state.
///
/// Cheap to clone: one `Arc` around the pool, the issuer, the declared
/// resources, and the metadata-document fetcher, plus which of the resources
/// this handle protects. The MCP router takes a handle, which is how an
/// endpoint and the server agree on the resource every token it accepts is
/// bound to; [`Server::for_resource`] hands out the handle for another one.
#[derive(Clone)]
pub struct Server {
    inner: Arc<Inner>,
    /// The index into `inner.resources` of the resource this handle protects.
    protects: usize,
}

struct Inner {
    pool: DbPool,
    /// Seals what an MCP tool call carries to its retry; see
    /// `crate::mcp::elicit`.
    secret_key: SecretKey,
    issuer: String,
    /// In declaration order; the first is the default a request naming no
    /// resource is granted.
    resources: Vec<Protected>,
    documents: document::Fetcher,
}

impl std::fmt::Debug for Server {
    /// Names what identifies the server; the pool renders as noise.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Server")
            .field("issuer", &self.inner.issuer)
            .field("resource", &self.protected().url)
            .field("scopes", self.scopes())
            .finish_non_exhaustive()
    }
}

impl Server {
    /// Builds the server for a deployment with one MCP endpoint, at `/mcp`.
    ///
    /// The issuer is `APP_URL`, the origin people and clients reach the
    /// application at, and the resource is that origin plus [`RESOURCE_PATH`],
    /// offering `scopes`. Outside production, Client ID Metadata Documents may
    /// be fetched from loopback hosts over `http`, which is what a test or a
    /// local client serving its own document needs; production fetches public
    /// `https` only.
    #[must_use]
    pub fn new(pool: DbPool, config: &AppConfig, scopes: Scopes) -> Self {
        Self::with_resources(
            pool,
            config,
            [ProtectedResource::new(RESOURCE_PATH, scopes)],
        )
    }

    /// Builds the server for a deployment serving several MCP endpoints.
    ///
    /// Each resource offers its own scopes and binds its own tokens; see
    /// [`ProtectedResource`]. The first is the default: the handle this
    /// returns protects it, the root metadata document describes it, and a
    /// client that names no `resource` is granted it.
    ///
    /// ```ignore
    /// let authorization = anubis::oauth_server::Server::with_resources(
    ///     pool.clone(),
    ///     &config,
    ///     [
    ///         ProtectedResource::new("/mcp", entrant_scopes),
    ///         ProtectedResource::new("/mcp/operator", operator_scopes),
    ///     ],
    /// );
    /// let operator = authorization.for_resource("/mcp/operator");
    /// ```
    ///
    /// # Panics
    /// Panics when `resources` is empty or declares one path twice: either is
    /// a mistake in the application's own composition, caught at boot.
    #[must_use]
    pub fn with_resources(
        pool: DbPool,
        config: &AppConfig,
        resources: impl IntoIterator<Item = ProtectedResource>,
    ) -> Self {
        let issuer = config.app_url.trim_end_matches('/').to_owned();
        let allow_loopback = config.environment != Environment::Production;

        let mut declared: Vec<Protected> = Vec::new();
        for resource in resources {
            assert!(
                declared
                    .iter()
                    .all(|earlier| earlier.declared.path() != resource.path()),
                "the resource {:?} is declared twice",
                resource.path(),
            );
            declared.push(Protected::new(&issuer, resource));
        }
        assert!(
            !declared.is_empty(),
            "an authorization server protects at least one resource",
        );

        Self {
            inner: Arc::new(Inner {
                pool,
                secret_key: config.secret_key.clone(),
                issuer,
                resources: declared,
                documents: document::Fetcher::new(allow_loopback),
            }),
            protects: 0,
        }
    }

    /// The handle protecting the resource declared at `path`.
    ///
    /// It shares everything with this one; only what [`Server::resource`],
    /// [`Server::scopes`], and the [`Bearer`] extractor answer for changes.
    ///
    /// # Panics
    /// Panics when no resource was declared at `path`, which is a mistake in
    /// the application's own composition.
    #[must_use]
    pub fn for_resource(&self, path: &str) -> Self {
        let protects = self
            .inner
            .resources
            .iter()
            .position(|resource| resource.declared.path() == path)
            .unwrap_or_else(|| panic!("no resource is declared at {path:?}"));
        Self {
            inner: Arc::clone(&self.inner),
            protects,
        }
    }

    /// The issuer identifier, `APP_URL` without a trailing slash.
    #[must_use]
    pub fn issuer(&self) -> &str {
        &self.inner.issuer
    }

    /// The resource this handle protects, such as `<issuer>/mcp`.
    #[must_use]
    pub fn resource(&self) -> &str {
        &self.protected().url
    }

    /// The path of the resource this handle protects, such as `/mcp`.
    #[must_use]
    pub fn resource_path(&self) -> &str {
        self.protected().declared.path()
    }

    /// The scopes the resource this handle protects offers.
    #[must_use]
    pub fn scopes(&self) -> &Scopes {
        self.protected().declared.scopes()
    }

    /// The URL of the Protected Resource Metadata of this handle's resource.
    #[must_use]
    pub fn resource_metadata_url(&self) -> String {
        self.protected().metadata_url(&self.inner.issuer)
    }

    fn protected(&self) -> &Protected {
        &self.inner.resources[self.protects]
    }

    /// Every declared resource, the default first.
    pub(crate) fn resources(&self) -> &[Protected] {
        &self.inner.resources
    }

    /// The resource a client's `resource` parameter names, when it names one
    /// this server protects.
    ///
    /// A parameter that is absent or empty names the default: RFC 8707 lets a
    /// client leave it out, and RFC 6749 section 3.1 (as RFC 8628 section 3.1
    /// repeats) says a parameter sent without a value was not sent.
    pub(crate) fn requested_resource(&self, presented: Option<&str>) -> Option<&Protected> {
        match presented.filter(|value| !value.is_empty()) {
            None => self.inner.resources.first(),
            Some(presented) => self
                .inner
                .resources
                .iter()
                .find(|resource| resource.is_named_by(presented)),
        }
    }

    /// The declared resource whose identifier a grant or a request stored.
    ///
    /// `None` for a resource the application has since stopped declaring:
    /// grants bound to it stay readable, by scope name alone.
    pub(crate) fn stored_resource(&self, url: &str) -> Option<&Protected> {
        self.inner
            .resources
            .iter()
            .find(|resource| resource.url == url)
    }

    /// Ends every connection `user_id` holds to the resource this handle
    /// protects, and no other, answering how many ended.
    ///
    /// For when a person's standing on one endpoint ends while the rest of
    /// their account stays: an operator demoted keeps the client they connected
    /// to the public endpoint and loses the one connected to the console.
    /// Every token of each grant stops working on its next request, and each
    /// grant records `oauth.revoked` under `attributed`, so the audit log names
    /// whoever ended it. It runs on the caller's connection, so it commits with
    /// the write that caused it, the way [`crate::audit::record`] does.
    ///
    /// ```ignore
    /// authorization
    ///     .for_resource("/mcp/operator")
    ///     .revoke_grants(transaction, &context.by(&operator.user), demoted.id)
    ///     .await?;
    /// ```
    ///
    /// # Errors
    /// Returns the database's error; the caller's transaction rolls back with it.
    pub async fn revoke_grants(
        &self,
        connection: &mut AsyncPgConnection,
        attributed: &crate::audit::Context,
        user_id: Uuid,
    ) -> QueryResult<usize> {
        grant::revoke_grants(connection, attributed, user_id, Some(self.resource())).await
    }

    pub(crate) fn pool(&self) -> &DbPool {
        &self.inner.pool
    }

    pub(crate) fn secret_key(&self) -> &SecretKey {
        &self.inner.secret_key
    }

    pub(crate) fn documents(&self) -> &document::Fetcher {
        &self.inner.documents
    }
}

/// Returns the authorization server's routes, to merge at the root.
///
/// The limiter is the application's one [`RateLimiter`]: registration,
/// authorization, and device authorization are charged per client address,
/// because all three are open to strangers and the last two may fetch a URL
/// the request names. Entering a device's user code is charged per client
/// address and per account, because a short code is what a guesser would
/// try. Session routes resolve [`crate::auth::CurrentUser`] through the pool
/// this router layers on itself.
pub fn router(server: &Server, rate_limit: &RateLimiter) -> Router {
    let mut router = Router::new()
        .route(
            "/.well-known/oauth-authorization-server",
            get(metadata::authorization_server),
        )
        // The root document describes the default resource, for a client
        // that falls back to it without the path its endpoint's challenge
        // named; RFC 9728 places it at the origin, which no endpoint is.
        .route(
            "/.well-known/oauth-protected-resource",
            get(metadata::protected_resource)
                .with_state(server.for_resource(server.resources()[0].declared.path())),
        );
    for resource in server.resources() {
        let path = resource.declared.path();
        router = router.route(
            &resource::metadata_path(path),
            get(metadata::protected_resource).with_state(server.for_resource(path)),
        );
    }

    router
        .route(
            "/oauth/register",
            post(client::register).layer(rate_limit.layer(Budget::ClientRegistration)),
        )
        .route(
            "/oauth/authorize",
            get(authorize::authorize).layer(rate_limit.layer(Budget::Authorization)),
        )
        .route(
            "/oauth/device_authorization",
            post(device::authorize).layer(rate_limit.layer(Budget::Authorization)),
        )
        .route(
            "/oauth/device_verification",
            post(device::verify).layer(rate_limit.layer(Budget::UserCodePerClient)),
        )
        .route(
            "/oauth/requests/{request_id}",
            get(authorize::show).post(authorize::decide),
        )
        .route("/oauth/token", post(token::exchange))
        .route("/oauth/revoke", post(token::revoke))
        .route("/oauth/connections", get(connections::list))
        .route(
            "/oauth/connections/{grant_id}",
            axum::routing::delete(connections::revoke),
        )
        .with_state(server.clone())
        .layer(Extension(server.pool().clone()))
        // Code entry charges the signed-in account as well as the address,
        // which only the handler can do once it knows who is signed in.
        .layer(Extension(rate_limit.clone()))
}

#[cfg(test)]
mod tests {
    use diesel_async::AsyncPgConnection;
    use diesel_async::pooled_connection::AsyncDieselConnectionManager;
    use diesel_async::pooled_connection::deadpool::Pool;

    use super::{ProtectedResource, Scopes, Server};

    fn server(app_url: &str) -> Server {
        with_resources(
            app_url,
            vec![ProtectedResource::new(super::RESOURCE_PATH, Scopes::new())],
        )
    }

    fn with_resources(app_url: &str, resources: Vec<ProtectedResource>) -> Server {
        let config = crate::config::AppConfig::from_lookup(|name| match name {
            "ANUBIS_ENV" => Some("test".to_owned()),
            "APP_URL" => Some(app_url.to_owned()),
            _ => None,
        })
        .expect("the test config parses");
        // Building a pool connects to nothing, and these tests never ask it
        // for a connection.
        let manager = AsyncDieselConnectionManager::<AsyncPgConnection>::new(
            "postgres://unused@127.0.0.1:9/unused",
        );
        let pool = Pool::builder(manager).build().expect("the pool builds");
        Server::with_resources(pool, &config, resources)
    }

    /// The backend redirects to the consent screen by path, so the starter's
    /// route and this constant are one contract in two languages. The check
    /// is textual for the same reason `spa.rs` checks the dev proxy that way,
    /// and the starter is what `anubis new` stamps into every application.
    #[test]
    fn the_starter_routes_the_consent_screen_where_the_backend_sends_it() {
        let urls = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../starter/frontend/src/urls.ts"
        ))
        .expect("the starter's urls are readable");

        assert!(
            urls.contains(&format!("consent: '{}'", super::CONSENT_PATH)),
            "starter/frontend/src/urls.ts must route UrlTree.consent at {}",
            super::CONSENT_PATH,
        );
    }

    /// The device grant's verification URI is the starter's code-entry page,
    /// and the page reads the two parameters the backend sends it with, so
    /// all three are one contract checked the same way.
    #[test]
    fn the_starter_routes_the_code_entry_page_where_the_backend_sends_it() {
        let urls = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../starter/frontend/src/urls.ts"
        ))
        .expect("the starter's urls are readable");

        for expected in [
            format!("deviceVerification: '{}'", super::DEVICE_PATH),
            format!("DEVICE_USER_CODE_PARAM = '{}'", super::USER_CODE_PARAM),
            format!("DEVICE_RESULT_PARAM = '{}'", super::DEVICE_RESULT_PARAM),
        ] {
            assert!(
                urls.contains(&expected),
                "starter/frontend/src/urls.ts must declare {expected}",
            );
        }
    }

    #[test]
    fn the_resource_is_the_mcp_endpoint_under_app_url() {
        let server = server("https://app.example.com/");

        assert_eq!(server.issuer(), "https://app.example.com");
        assert_eq!(server.resource(), "https://app.example.com/mcp");
        assert_eq!(
            server.resource_metadata_url(),
            "https://app.example.com/.well-known/oauth-protected-resource/mcp",
        );
    }

    #[test]
    fn a_resource_matches_in_any_case_and_with_a_trailing_slash() {
        let server = server("https://app.example.com");
        let named = |presented: &str| {
            server
                .requested_resource(Some(presented))
                .map(|resource| resource.url.as_str())
        };

        assert_eq!(
            named("https://app.example.com/mcp"),
            Some("https://app.example.com/mcp")
        );
        assert!(named("HTTPS://APP.EXAMPLE.COM/mcp").is_some());
        assert!(named("https://app.example.com/mcp/").is_some());
        assert!(named("https://app.example.com/MCP").is_none());
        assert!(named("https://evil.example/mcp").is_none());
        assert!(named("https://app.example.com/mcp#x").is_none());
        assert!(named("https://app.example.com").is_none());
    }

    /// The operator endpoint beside the public one: each answers for its own
    /// resource and scopes, and a request naming neither is the default's.
    #[test]
    fn a_second_resource_binds_and_describes_itself() {
        let entrant = Scopes::new().scope("samples:read", "Browse samples");
        let operator = Scopes::new().scope("console:read", "Read the console");
        let server = with_resources(
            "https://app.example.com",
            vec![
                ProtectedResource::new(super::RESOURCE_PATH, entrant.clone()),
                ProtectedResource::new("/mcp/operator", operator.clone()),
            ],
        );

        assert_eq!(server.resource(), "https://app.example.com/mcp");
        assert_eq!(server.scopes(), &entrant);

        let console = server.for_resource("/mcp/operator");
        assert_eq!(console.resource(), "https://app.example.com/mcp/operator");
        assert_eq!(console.resource_path(), "/mcp/operator");
        assert_eq!(console.scopes(), &operator);
        assert_eq!(
            console.resource_metadata_url(),
            "https://app.example.com/.well-known/oauth-protected-resource/mcp/operator",
        );

        let defaulted = |presented: Option<&str>| {
            server
                .requested_resource(presented)
                .map(|resource| resource.url.clone())
        };
        assert_eq!(
            defaulted(None).as_deref(),
            Some("https://app.example.com/mcp")
        );
        assert_eq!(
            defaulted(Some("")).as_deref(),
            Some("https://app.example.com/mcp")
        );
        assert_eq!(
            defaulted(Some("https://app.example.com/mcp/operator")).as_deref(),
            Some("https://app.example.com/mcp/operator"),
        );
        assert!(
            server
                .stored_resource("https://app.example.com/mcp/retired")
                .is_none(),
            "a resource no longer declared is nobody's",
        );
    }

    #[test]
    #[should_panic(expected = "declared twice")]
    fn a_resource_is_declared_once() {
        let _server = with_resources(
            "https://app.example.com",
            vec![
                ProtectedResource::new("/mcp/operator", Scopes::new()),
                ProtectedResource::new("/mcp/operator", Scopes::new()),
            ],
        );
    }

    #[test]
    #[should_panic(expected = "no resource is declared")]
    fn a_handle_for_an_undeclared_resource_is_a_bug() {
        let _handle = server("https://app.example.com").for_resource("/mcp/operator");
    }
}
