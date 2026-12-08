//! The application: its domain models, routes, migrations, and permissions.
//!
//! `main.rs` is the composition root that boots a server around this library.
//! Keeping the application itself in a library is what lets `tests/` drive the
//! real routers, so the living templates in [`scaffolding`] stay honest.

pub mod scaffolding;
mod schema;
// 🐺 anubis:modules

use anubis::db::DbPool;
use anubis::jobs::WorkerBuilder;
use anubis::roles::RoleSet;
use axum::Router;
use diesel_migrations::{EmbeddedMigrations, embed_migrations};
use utoipa::OpenApi;

/// The application's role definitions, embedded at compile time.
pub const ROLES_YML: &str = include_str!("../../config/roles.yml");

/// The application's subscription plans, embedded at compile time.
///
/// Validated at boot by `main.rs` and by the test below, so a bad edit fails
/// the build rather than a customer's checkout. See `docs/billing.md`.
pub const BILLING_YML: &str = include_str!("../../config/billing.yml");

/// The application's legal documents and cookie consent categories.
///
/// Validated at boot by `main.rs` and by the test below, the same way as
/// `config/billing.yml`. See `docs/legal.md`.
pub const LEGAL_YML: &str = include_str!("../../config/legal.yml");

/// The application's own migrations, compiled into the binary.
///
/// Apply them with `anubis::db::run_app_migrations` after the framework's:
/// application tables reference `teams`, and the shared `set_updated_at()`
/// trigger function must already exist.
pub const APP_MIGRATIONS: EmbeddedMigrations = embed_migrations!("./migrations");

/// The application's own routes, mounted at `/account`.
///
/// One statement per model, so `anubis scaffold model` can insert a new mount
/// above the anchor and have the result already be `rustfmt`-clean. Keep the
/// anchor where it is.
pub fn account_router(pool: &DbPool, roles: &RoleSet) -> Router {
    let mut router = Router::new();
    router = router.merge(scaffolding::absolutely_abstract::router(
        pool.clone(),
        roles.clone(),
    ));
    router = router.merge(scaffolding::completely_concrete::router(
        pool.clone(),
        roles.clone(),
    ));
    router = router.merge(scaffolding::exceedingly_granular::router(
        pool.clone(),
        roles.clone(),
    ));
    router = router.merge(scaffolding::merely_peripheral::router(
        pool.clone(),
        roles.clone(),
    ));
    router = router.merge(scaffolding::incidentally_linked::router(
        pool.clone(),
        roles.clone(),
    ));
    // 🐺 anubis:routes
    router
}

/// The application's own `/api/v1` routes, mounted beside the framework's.
///
/// Same models as [`account_router`], authenticated with a platform
/// application's bearer token instead of a session. One statement per model,
/// for the same reason: an inserted mount is already `rustfmt`-clean.
pub fn api_v1_router(pool: &DbPool, roles: &RoleSet) -> Router {
    let mut router = Router::new();
    router = router.merge(scaffolding::absolutely_abstract::api_router(
        pool.clone(),
        roles.clone(),
    ));
    router = router.merge(scaffolding::completely_concrete::api_router(
        pool.clone(),
        roles.clone(),
    ));
    router = router.merge(scaffolding::exceedingly_granular::api_router(
        pool.clone(),
        roles.clone(),
    ));
    // 🐺 anubis:api-routes
    router
}

/// The application's incoming webhook receivers, mounted at `/webhooks`.
///
/// Unauthenticated by construction: a provider posting an event carries no
/// session and no bearer token, only a signature its own endpoint checks. They
/// are deliberately kept out of [`account_router`] for that reason, and out of
/// the rate limiter's way: webhooks arrive at machine rates, and the budgets
/// that protect sign-in would turn a burst of real events into a provider's
/// retry storm.
///
/// One statement per provider, so `anubis scaffold webhook` can insert a new
/// mount above the anchor and have the result already be `rustfmt`-clean. Keep
/// the anchor where it is.
pub fn webhooks_router(pool: &DbPool) -> Router {
    let mut router = Router::new();
    router = router.merge(scaffolding::hypothetically_remote::router(pool.clone()));
    // 🐺 anubis:webhook-routes
    router
}

/// The scopes a connected client may ask this application for.
///
/// Each is one permission a person approves on the consent screen, named the
/// way it reads in a token (`projects:read`) and described the way it reads on
/// that screen. None are declared yet: a connection still proves who it acts
/// for, which is all the framework's `whoami` tool needs. Declare a scope here
/// before a tool in [`mcp_tools`] requires it; see `docs/oauth-server.md`.
#[must_use]
pub fn oauth_scopes() -> anubis::oauth_server::Scopes {
    anubis::oauth_server::Scopes::new()
}

/// The tools Claude Code, Claude Desktop, or Codex may call once connected.
///
/// Every tool runs as the person who approved the connection, through
/// `ToolCall::caller`, under the scopes they granted. One statement per tool,
/// for the same reason [`account_router`] mounts one router per statement.
/// See `docs/mcp.md`.
#[must_use]
pub fn mcp_tools() -> anubis::mcp::Registry {
    let mut tools = anubis::mcp::Registry::new("Anubis starter", env!("CARGO_PKG_VERSION"));
    tools = tools.tool(anubis::mcp::whoami());
    tools
}

/// The application's outgoing webhook declarations.
///
/// Every scaffolded model already publishes `<model>.created`, `.updated`, and
/// `.destroyed`. An event of the application's own (an order shipped, a
/// server started) is declared here before anything emits it, with the label
/// a settings screen shows and, optionally, a renderer for Discord and Slack
/// endpoints; a product that sells webhooks adds an `EndpointGate` that may
/// refuse a new endpoint with a `402`. `main.rs` hands the same options to the
/// Developers routes and to the worker's deliverer. None are declared yet; see
/// `docs/webhooks.md`.
#[must_use]
pub fn webhook_options() -> anubis::webhooks::Options {
    let events = anubis::webhooks::Events::new();
    anubis::webhooks::Options::new().events(events)
}

/// The events the deployment's staff channels may subscribe to.
///
/// The framework's own (sign-ups, new organizations, error reports, the
/// credentials' news, a release going live, and user reports) come first. An
/// event of the application's (an order refunded, a server created) is
/// declared here with `.declare(..)`, with the label and description the staff
/// channels screen shows and a renderer to the Slack or Discord message, and
/// emitted with `anubis::staff_channels::emit` in the transaction that caused
/// it. `main.rs` hands these to the routes and the worker alike. None are
/// declared yet; see `docs/staff-channels.md`.
#[must_use]
pub fn staff_channel_events() -> anubis::staff_channels::Events {
    anubis::staff_channels::Events::framework()
}

/// The application's own background jobs, registered on the worker.
///
/// `main.rs` builds the worker with the framework's jobs and hands it here, so
/// an application's own registrations live with the application. One statement
/// per job, for the same reason [`account_router`] mounts one router per
/// statement. Keep the anchor where it is.
#[must_use]
pub fn register_jobs(pool: &DbPool, mut worker: WorkerBuilder) -> WorkerBuilder {
    worker = scaffolding::hypothetically_remote::register_jobs(pool, worker);
    // 🐺 anubis:jobs
    worker
}

/// The application's OpenAPI 3.1 document, and the identity of its v1 API.
///
/// The application owns the document: this derive carries the title, the
/// version, and the description a consumer reads, and the merges below add
/// the paths and schemas. The framework's half comes first (its `/team`
/// endpoint, the bearer security scheme, and the shared schemas), then one
/// line per scaffolded model. `merge` never touches `info`, so the identity
/// declared here always wins, and a version freezes with this application
/// rather than with the framework release it was generated against.
#[derive(OpenApi)]
#[openapi(info(
    title = "Anubis starter application API",
    version = "1",
    description = "The versioned public REST API. Authenticate with a \
                   platform application bearer token from the Developers \
                   section.",
))]
struct ApiDoc;

/// Builds the merged document served at `/api/v1/openapi.json` and `/docs`.
///
/// `anubis client generate-ts --from <file>` renders it as the frontend's
/// generated client, and `<binary> openapi` exports it for that.
#[must_use]
pub fn openapi() -> utoipa::openapi::OpenApi {
    let mut document = ApiDoc::openapi();
    document.merge(anubis::api::v1::openapi());
    document.merge(scaffolding::absolutely_abstract::openapi());
    document.merge(scaffolding::completely_concrete::openapi());
    document.merge(scaffolding::exceedingly_granular::openapi());
    // 🐺 anubis:api-docs
    document
}

#[cfg(test)]
mod tests {
    use anubis::billing::PlanSet;
    use anubis::legal::DocumentSet;
    use anubis::roles::RoleSet;

    use super::{BILLING_YML, LEGAL_YML, ROLES_YML, openapi};

    #[test]
    fn the_document_merges_the_framework_and_every_model() {
        let document = serde_json::to_value(openapi()).expect("the document must serialize");

        assert_eq!(
            document["info"]["title"], "Anubis starter application API",
            "the application owns the document's identity",
        );
        assert!(
            document["paths"]["/api/v1/team"].is_object(),
            "the framework's half must merge in: {document}",
        );
        for path in [
            "/api/v1/creative-concepts",
            "/api/v1/creative-concepts/{creative_concept_id}",
            "/api/v1/creative-concepts/{creative_concept_id}/tangible-things",
            "/api/v1/tangible-things/{tangible_thing_id}",
            "/api/v1/tangible-things/{tangible_thing_id}/granular-details",
            "/api/v1/granular-details/{granular_detail_id}",
        ] {
            assert!(
                document["paths"][path].is_object(),
                "{path} must be documented: {document}",
            );
        }
        for schema in [
            "CreativeConceptView",
            "TangibleThingView",
            "GranularDetailView",
            "ErrorV1",
        ] {
            assert!(
                document["components"]["schemas"][schema].is_object(),
                "{schema} must be registered: {document}",
            );
        }
        assert!(
            document["components"]["securitySchemes"]["bearer_token"].is_object(),
            "the bearer scheme must merge in: {document}",
        );
    }

    #[test]
    fn the_embedded_roles_file_is_valid() {
        let set = RoleSet::from_yaml(ROLES_YML).expect("config/roles.yml must be valid");
        for role in ["default", "editor", "billing", "admin"] {
            assert!(set.is_defined(role), "baseline role {role:?} must exist");
        }
    }

    #[test]
    fn the_embedded_plans_file_is_valid() {
        let plans = PlanSet::from_yaml(BILLING_YML).expect("config/billing.yml must be valid");

        assert_eq!(
            plans.free().key(),
            "free",
            "an organization with no subscription is on the free plan",
        );
        let pro = plans.find("pro").expect("the example paid plan must exist");
        assert!(
            pro.price(anubis::billing::Interval::Monthly).is_some(),
            "a paid plan sells at least one interval",
        );
        let wallet = plans.wallet().expect("the starter sells credit");
        assert_eq!(wallet.currency(), "usd");
    }

    #[test]
    fn the_embedded_legal_file_is_valid() {
        let documents = DocumentSet::from_yaml(LEGAL_YML).expect("config/legal.yml must be valid");

        for key in ["terms_and_conditions", "privacy_notice"] {
            let document = documents
                .find(key)
                .unwrap_or_else(|| panic!("the starter publishes {key}"));
            assert!(
                document.requires_acceptance(),
                "{key} must be accepted at sign-up and on every new version",
            );
        }
        let cookies = documents
            .cookies()
            .expect("the starter asks for cookie consent");
        assert!(
            documents.find(cookies.policy()).is_some(),
            "the cookie banner records the version of a document the starter publishes",
        );
    }

    #[test]
    fn every_scaffolded_model_is_granted_permissions() {
        let set = RoleSet::from_yaml(ROLES_YML).expect("config/roles.yml must be valid");
        let editor = set.grants("editor").expect("editor must be defined");

        for model in [
            "CreativeConcept",
            "TangibleThing",
            "GranularDetail",
            "PeripheralNotion",
        ] {
            assert!(
                editor.contains_key(model),
                "{model} must be granted to editors in config/roles.yml",
            );
        }
    }
}
