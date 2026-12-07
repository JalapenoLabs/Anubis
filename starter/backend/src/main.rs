//! The Anubis starter application server.
//!
//! The composition root: it reads configuration, migrates the database, seeds
//! the operator the environment names, and mounts the framework's routers
//! alongside the application's own
//! [`account_router`], with the built frontend behind them all. The
//! application itself lives in the library beside this file, which is what
//! lets the integration tests drive the real routers.
//!
//! Everything a production server needs around that router, the probes,
//! request ids, request logging, timeouts, security headers, and a graceful
//! shutdown, comes from the one call to [`anubis::server::serve`]. See
//! `docs/server.md`.

use anubis::billing::PlanSet;
use anubis::config::AppConfig;
use anubis::roles::RoleSet;
use anubis::{db, server, telemetry};
use anubis_starter::{
    APP_MIGRATIONS, BILLING_YML, ROLES_YML, account_router, api_v1_router, mcp_tools, oauth_scopes,
    openapi, register_jobs, webhook_options, webhooks_router,
};
use axum::Router;
use mimalloc::MiMalloc;

#[global_allocator]
static GLOBAL: MiMalloc = MiMalloc;

/// The one argument the binary answers instead of serving.
///
/// The merged OpenAPI document belongs to the application, so the application
/// is what exports it: `anubis client generate-ts --from <file>` renders that
/// export as the frontend's generated client, and CI fails on drift. Answering
/// it here, before any configuration is read, keeps the export runnable
/// without a database.
const EXPORT_OPENAPI: &str = "openapi";

#[tokio::main]
async fn main() {
    if std::env::args().nth(1).as_deref() == Some(EXPORT_OPENAPI) {
        let document =
            serde_json::to_string_pretty(&openapi()).expect("the OpenAPI document must serialize");
        println!("{document}");
        return;
    }

    let config = AppConfig::from_env().expect("invalid environment configuration");
    telemetry::init(&config).expect("failed to install the tracing subscriber");

    let (roles, plans) = definitions();

    let database = config
        .database
        .as_ref()
        .expect("DATABASE_URL is required (e.g. postgres://user:pass@localhost/app_development)");

    // Framework tables first: the application's reference them.
    db::run_pending_migrations(database.url())
        .await
        .expect("failed to run framework migrations");
    db::run_app_migrations(database.url(), APP_MIGRATIONS)
        .await
        .expect("failed to run application migrations");
    let pool = db::connect(database.url())
        .await
        .expect("failed to connect to the database");

    // ANUBIS_INITIAL_ADMIN_EMAIL, when the deployment sets it. The platform
    // tier has no roster to appoint the first operator through, so the
    // environment is what appoints them. Idempotent, and never a password
    // reset; see docs/tenancy.md.
    anubis::platform::ensure_initial_admin(&pool, &config, &roles)
        .await
        .expect("failed to seed the initial admin");

    // SMTP when SMTP_URL is set, otherwise the log mailer, which prints emails
    // and their action links to the console.
    let mailer = anubis::mail::Mailer::from_config(&config).expect("invalid mail configuration");

    // Realtime channels: the event sequence, the replay buffers, and the
    // fanout live in Redis when REDIS_URL is set and in process otherwise.
    // Clone this into handlers and jobs that publish events. To keep more
    // events for a topic than the default 64 per channel, build it with
    // `Channels::builder().retain(..)`; see docs/realtime.md.
    let channels = anubis::realtime::Channels::from_config(&config)
        .await
        .expect("REDIS_URL must name a reachable Redis");

    // One limiter for the whole application: the inbox budget a password reset
    // charges is the one an invitation charges, because two limiters would be
    // two budgets and one inbox would take both.
    let rate_limit = anubis::rate_limit::RateLimiter::new(&config.rate_limit);

    // The application's own webhook events and its say over new endpoints,
    // shared by the Developers routes and the worker's deliverer so an event
    // reads the same wherever it is subscribed from.
    let webhook_options = webhook_options();

    let app = Router::new()
        // Public profile pictures at /users/{user_id}/avatar.
        .merge(anubis::auth::avatar_router(pool.clone()))
        // The realtime event stream at /realtime.
        .merge(anubis::realtime::router(pool.clone(), channels.clone()))
        // The signed-in user's notification inbox at /account/notifications,
        // beside the application's own account routes below.
        .nest("/account", anubis::notifications::router(pool.clone()))
        // The team's audit log, read-only, beside the records it is about.
        .nest(
            "/account",
            anubis::audit::router(pool.clone(), roles.clone()),
        )
        // To look at every uploaded avatar before it is stored (an explicit
        // content classifier, say), mount `anubis::auth::router_with` with
        // `anubis::auth::Options::new().image_screen(..)`; see docs/api.md.
        .nest(
            "/auth",
            anubis::auth::router(pool.clone(), mailer.clone(), &config, &rate_limit),
        )
        // The plans reach tenancy because the `seats` limit is enforced where
        // people join: an invitation past the plan's seats is refused, and a
        // membership change tells Stripe the new count.
        .nest(
            "/tenancy",
            anubis::tenancy::router(
                pool.clone(),
                mailer,
                roles.clone(),
                Some(plans.clone()),
                &config,
                &rate_limit,
            ),
        )
        // The plan an organization is on, and the Stripe redirects that change
        // it. Without STRIPE_SECRET_KEY the read still answers and the writes
        // answer 503; see docs/billing.md.
        .nest(
            "/billing",
            anubis::billing::router(pool.clone(), roles.clone(), plans.clone(), &config),
        )
        // Stripe's own events, at /webhooks/stripe-billing. Framework-mounted
        // because the subscription lifecycle is the framework's, and named so
        // that an application scaffolding its own Stripe receiver keeps
        // /webhooks/stripe for itself.
        .nest(
            "/webhooks",
            anubis::billing::webhook_router(pool.clone(), &config),
        )
        .nest(
            "/developers",
            anubis::api::management::router(pool.clone(), roles.clone()),
        )
        // Outgoing webhook subscriptions, their delivery log, and the events
        // they may subscribe to, beside the platform applications above.
        .nest(
            "/developers",
            anubis::webhooks::router_with(
                pool.clone(),
                roles.clone(),
                &config,
                webhook_options.clone(),
            ),
        )
        // The application owns its v1 surface: the framework's endpoints, the
        // application's own, and the merged document at /openapi.json and
        // /docs, in one call.
        .nest(
            "/api/v1",
            anubis::api::v1::router_with(pool.clone(), api_v1_router(&pool, &roles), openapi()),
        )
        .nest("/account", account_router(&pool, &roles))
        .merge(connected_clients(&pool, &config, &rate_limit))
        // Incoming webhooks from third parties. Unauthenticated on purpose,
        // and mounted outside /account so no guard ever asks a provider for a
        // session it does not have.
        .nest("/webhooks", webhooks_router(&pool))
        // Application routes guard with TeamMember / OrganizationMember /
        // CurrentUser through these extensions.
        .layer(anubis::guard::layer(pool.clone(), roles));

    let app = behind_the_spa(app, &config);

    // Background jobs run in this process, in a worker built beside this one.
    let worker = worker(&pool, plans, &config, channels, &webhook_options);

    let (stop_worker, worker_stops) = tokio::sync::oneshot::channel::<()>();
    let working = tokio::spawn(worker.run(async move {
        let _stopped = worker_stops.await;
    }));

    // The framework owns everything from here: the probes, the middleware, the
    // accept loop, and draining in-flight requests on SIGTERM or ctrl-c.
    server::serve(app, pool, &config)
        .await
        .expect("the server terminated unexpectedly");

    // The worker keeps running until the server has drained, because a request
    // still finishing may yet enqueue work. Then it drains its own in-flight
    // jobs, so a deploy never kills a job mid-flight.
    let _listening = stop_worker.send(());
    working
        .await
        .expect("the job worker must shut down cleanly");
}

/// The application's roles and plans, validated before anything is served.
///
/// # Panics
/// Panics when either file is invalid, so a bad edit stops the boot.
fn definitions() -> (RoleSet, PlanSet) {
    // Validated at boot so a bad roles.yml edit can never reach traffic.
    let roles = RoleSet::from_yaml(ROLES_YML).expect("config/roles.yml is invalid");
    tracing::info!(
        roles.count = roles.role_keys().count(),
        "role definitions loaded: {{roles.count}} roles",
    );

    // Same discipline as roles: a bad billing.yml edit stops the boot rather
    // than a customer's checkout.
    let plans = PlanSet::from_yaml(BILLING_YML).expect("config/billing.yml is invalid");
    tracing::info!(
        billing.plan.count = plans.plans().len(),
        billing.plan.free = plans.free().key(),
        "subscription plans loaded: {{billing.plan.count}} plans, free plan \
         {{billing.plan.free}}",
    );

    (roles, plans)
}

/// The OAuth authorization server and the MCP endpoint its tokens open.
///
/// A person adds this deployment's `/mcp` to Claude Code, Claude Desktop, or
/// Codex, signs in once in the browser, and approves the client; from then on
/// the client calls the application's tools as them. Both routers merge at the
/// root, because the discovery documents live at well-known paths RFC 8414 and
/// RFC 9728 fix. See docs/oauth-server.md and docs/mcp.md.
fn connected_clients(
    pool: &anubis::db::DbPool,
    config: &AppConfig,
    rate_limit: &anubis::rate_limit::RateLimiter,
) -> Router {
    let authorization = anubis::oauth_server::Server::new(pool.clone(), config, oauth_scopes());
    Router::new()
        .merge(anubis::oauth_server::router(&authorization, rate_limit))
        .merge(anubis::mcp::router(&authorization, mcp_tools()))
}

/// Puts the built frontend behind `app`, when this process is serving it.
///
/// In production the built frontend ships with the binary: every path the
/// routers declined resolves to the SPA, so a cold load of a client route
/// works. `/account` joins the framework's own prefixes (`/webhooks` among
/// them) as a place where an unmatched path is a JSON 404 rather than
/// index.html: a caller that asked for JSON deserves an error it can act on,
/// not an HTML page and a `200`. Unset `SPA_DIR` leaves the browser to the Vite
/// dev server, which is the development default.
///
/// # Panics
/// Panics when `SPA_DIR` names something that is not a built frontend, which is
/// a deployment mistake worth stopping the boot for.
fn behind_the_spa(app: Router, config: &AppConfig) -> Router {
    let Some(dir) = &config.spa_dir else {
        return app;
    };

    let assets = anubis::spa::Assets::new(dir)
        .expect("SPA_DIR must point at a built frontend (yarn build)")
        .reserve("/account");
    app.fallback_service(assets.into_service())
}

/// Builds the background job worker this process runs.
///
/// Registering a job is the whole of the wiring: it subscribes the worker to
/// that job's queue and captures whatever the handler needs. Five jobs are the
/// framework's own, outgoing webhook delivery, the notification ping, the two
/// halves of the Stripe subscription lifecycle, and the wallet's auto-recharge;
/// the application's are
/// registered by `register_jobs`, which is where a scaffolded job lands.
fn worker(
    pool: &anubis::db::DbPool,
    plans: PlanSet,
    config: &AppConfig,
    channels: anubis::realtime::Channels,
    webhook_options: &anubis::webhooks::Options,
) -> anubis::jobs::Worker {
    let deliverer =
        anubis::webhooks::Deliverer::with_options(pool.clone(), config, webhook_options);
    let reconciler = anubis::billing::Reconciler::new(pool.clone(), plans, config);
    let seats = reconciler.clone();
    let recharger = reconciler.clone();
    // A notification commits with the write that caused it; this is what tells
    // the recipient's browser to refetch once that commit has happened.
    let pinger = anubis::notifications::Pinger::new(channels);

    let worker = anubis::jobs::Worker::builder(pool.clone())
        .register(move |job: anubis::webhooks::DeliverWebhook| {
            let deliverer = deliverer.clone();
            async move { deliverer.deliver(job).await }
        })
        .register(move |job: anubis::notifications::PingRecipient| {
            let pinger = pinger.clone();
            async move { pinger.ping(job).await }
        })
        // Stripe's events become subscription rows here, on their own queue.
        .register(move |job: anubis::billing::ProcessStripeEvent| {
            let reconciler = reconciler.clone();
            async move { reconciler.process(job).await }
        })
        // And a membership change becomes the seat count Stripe bills for.
        .register(move |job: anubis::billing::SyncSeats| {
            let seats = seats.clone();
            async move { seats.sync_seats(job).await }
        })
        // And a spend that leaves the wallet below its auto-recharge
        // threshold becomes one charge of the saved card.
        .register(move |job: anubis::billing::RechargeWallet| {
            let recharger = recharger.clone();
            async move { recharger.recharge_wallet(job).await }
        });

    register_jobs(pool, worker).build()
}
