//! The Anubis starter application server.
//!
//! The composition root: it reads configuration, migrates the database, seeds
//! the operator the environment names, opens the credentials store, and mounts
//! the framework's routers alongside the application's own
//! [`account_router`], with the built frontend behind them all. The
//! application itself lives in the library beside this file, which is what
//! lets the integration tests drive the real routers.
//!
//! Everything a production server needs around that router, the probes,
//! request ids, request logging, timeouts, security headers, and a graceful
//! shutdown, comes from the one call to [`anubis::server::serve`]. See
//! `docs/server.md`.

use std::sync::Arc;

use anubis::billing::PlanSet;
use anubis::config::AppConfig;
use anubis::credentials::Credentials;
use anubis::legal::DocumentSet;
use anubis::reporting::{self, Reporter, Source};
use anubis::roles::RoleSet;
use anubis::staff_channels::StaffChannels;
use anubis::{db, server, telemetry};
use anubis_starter::{
    APP_MIGRATIONS, BILLING_YML, LEGAL_YML, ROLES_YML, account_router, api_v1_router, mcp_tools,
    oauth_scopes, openapi, register_jobs, staff_channel_events, webhook_options, webhooks_router,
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

/// The query parameters whose values a browser's error report keeps: the ones
/// the frontend navigates with (`urls.ts`), which reproduce a fault. Every
/// other value, a reset token or a device's code among them, is masked. The
/// frontend's reporter keeps the same; this copy is the one that counts.
const KEPT_QUERY_PARAMETERS: [&str; 3] = ["next", "error", "result"];

#[tokio::main]
#[expect(
    clippy::too_many_lines,
    reason = "the composition root reads top to bottom in the order the application starts"
)]
async fn main() {
    if std::env::args().nth(1).as_deref() == Some(EXPORT_OPENAPI) {
        let document =
            serde_json::to_string_pretty(&openapi()).expect("the OpenAPI document must serialize");
        println!("{document}");
        return;
    }

    let config = AppConfig::from_env().expect("invalid environment configuration");

    // Every ERROR line, panic, and unexplained 500 becomes an error report,
    // filed as one GitHub issue per fault once an operator stores the token.
    // Reports wait in the reporter until the pool exists; see docs/reporting.md.
    let (reporter, inbox) = Reporter::new(Source::Server);
    telemetry::init_with_reporting(&config, &reporter)
        .expect("failed to install the tracing subscriber");
    reporting::install_panic_hook(reporter.clone());

    let (roles, plans, documents) = definitions();
    let pool = database(&config, &roles).await;

    let (stop_reporting, reporting_stops) = tokio::sync::oneshot::channel::<()>();
    let recording = tokio::spawn(inbox.run(pool.clone(), async move {
        let _stopped = reporting_stops.await;
    }));

    // Stripe's keys, the mail relay, the sign-in providers, and the GitHub
    // token live in the database, sealed under ANUBIS_SECRET_KEY, and every
    // process reads a replaced one at once. A value still in the environment
    // seeds the store the first time it meets that name. To declare the
    // application's own, start from `Catalog::framework()` and pass it to
    // `.catalog(..)`; see docs/credentials.md.
    //
    // Every change to one, a near expiry, and a provider's refusal are posted
    // to the staff channels that subscribe to them, through the relay.
    let credentials = Credentials::builder(pool.clone(), &config, &roles)
        .relay(anubis::staff_channels::CredentialRelay)
        .start()
        .await
        .expect("failed to open the credentials store");

    // The Slack and Discord channels operators point the deployment's events
    // at, each choosing its own from none. Their addresses are sealed in the
    // credentials store; the application's own events are declared in
    // `staff_channel_events`. See docs/staff-channels.md.
    let staff_channels = StaffChannels::builder(pool.clone(), &config, &credentials, &roles)
        .events(staff_channel_events())
        .build();
    announce_release(&pool).await;

    // SMTP when an operator stores a relay, otherwise the log mailer, which
    // prints emails and their action links to the console.
    let mailer = anubis::mail::Mailer::from_credentials(&credentials);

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

    // The routes a browser reports its own faults through, and people their
    // feedback and bug reports. A browser's stack is mapped back to source
    // through the build's maps when SOURCE_MAPS_DIR names them, and a report
    // from someone not signed in passes Cloudflare Turnstile with the secret
    // the credentials store holds. See docs/reporting.md.
    let intake = reporting::Intake::builder(pool.clone(), &credentials, &rate_limit)
        .source_maps(source_maps(&config))
        .server_build(env!("CARGO_PKG_VERSION"))
        .kept_query_parameters(KEPT_QUERY_PARAMETERS);
    // The framework's policy (`script-src 'self'`) governs the page only when
    // this process serves it; behind Vite's development server, which runs
    // inline script of its own, a frame at the page's path is the page's.
    let intake = if config.spa_dir.is_some() {
        intake.inline_script_forbidden().build()
    } else {
        intake.build()
    };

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
        // Accepting legal documents and recording a cookie decision, at
        // /account/legal. See docs/legal.md.
        .nest("/account", anubis::legal::router(pool.clone()))
        // The team's audit log, read-only, beside the records it is about.
        .nest(
            "/account",
            anubis::audit::router(pool.clone(), roles.clone()),
        )
        // Sign-in providers come from the credentials store. To look at every
        // uploaded avatar before it is stored (an explicit content classifier,
        // say), add `.image_screen(..)` to these options; see docs/api.md.
        .nest(
            "/auth",
            anubis::auth::router_with(
                pool.clone(),
                mailer.clone(),
                &config,
                &rate_limit,
                anubis::auth::Options::new().credentials(&credentials),
            ),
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
        // it. Until an operator stores STRIPE_SECRET_KEY the read still answers
        // and the writes answer 503; see docs/billing.md.
        .nest(
            "/billing",
            anubis::billing::router(
                pool.clone(),
                roles.clone(),
                plans.clone(),
                &config,
                &credentials,
            ),
        )
        // Stripe's own events, at /webhooks/stripe-billing. Framework-mounted
        // because the subscription lifecycle is the framework's, and named so
        // that an application scaffolding its own Stripe receiver keeps
        // /webhooks/stripe for itself.
        .nest(
            "/webhooks",
            anubis::billing::webhook_router(pool.clone(), &credentials),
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
        // The deployment's credentials, for its operators, and the public
        // settings a browser may read.
        .nest(
            "/platform",
            anubis::credentials::router(credentials.clone()),
        )
        // The staff channels, their events, a test message, and each one's
        // delivery log, for the same operators.
        .nest(
            "/platform",
            anubis::staff_channels::router(staff_channels.clone()),
        )
        .merge(connected_clients(&pool, &config, &rate_limit))
        // A browser's faults at /reporting/errors, and feedback and bug
        // reports at /reporting/user-reports. An application with a feedback
        // system of its own mounts the first alone.
        .nest(
            "/reporting",
            reporting::errors_router(intake.clone()).merge(reporting::user_reports_router(intake)),
        )
        // Incoming webhooks from third parties. Unauthenticated on purpose,
        // and mounted outside /account so no guard ever asks a provider for a
        // session it does not have.
        .nest("/webhooks", webhooks_router(&pool))
        // Application routes guard with TeamMember / OrganizationMember /
        // CurrentUser through these extensions.
        .layer(anubis::guard::layer(pool.clone(), roles))
        // The legal gate: every signed-in route answers 403 until the account
        // accepts the current version of each document that requires it.
        .layer(anubis::legal::layer(documents.clone()));

    let app = reporting::instrument(behind_the_spa(app, &config, &documents), reporter);

    // Background jobs run in this process, in a worker built beside this one.
    let worker = worker(
        &pool,
        plans,
        &config,
        channels,
        &webhook_options,
        &credentials,
        staff_channels,
    );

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

    // Last, so a panic while draining is still recorded.
    let _recording = stop_reporting.send(());
    recording
        .await
        .expect("the error report inbox must shut down cleanly");
}

/// Migrates the database, connects to it, and seeds the operator the environment names.
///
/// # Panics
/// Panics when `DATABASE_URL` is unset, a migration fails, or the database
/// cannot be reached: nothing can be served without it.
async fn database(config: &AppConfig, roles: &RoleSet) -> db::DbPool {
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
    anubis::platform::ensure_initial_admin(&pool, config, roles)
        .await
        .expect("failed to seed the initial admin");

    pool
}

/// The application's roles, plans, and legal documents, validated before anything is served.
///
/// # Panics
/// Panics when any of the files is invalid, so a bad edit stops the boot.
fn definitions() -> (RoleSet, PlanSet, DocumentSet) {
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

    // And a bad legal.yml stops the boot rather than the sign-up page.
    let documents = DocumentSet::from_yaml(LEGAL_YML).expect("config/legal.yml is invalid");
    tracing::info!(
        legal.document.count = documents.documents().len(),
        "legal documents loaded: {{legal.document.count}} documents",
    );

    (roles, plans, documents)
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
fn behind_the_spa(app: Router, config: &AppConfig, documents: &DocumentSet) -> Router {
    let Some(dir) = &config.spa_dir else {
        return app;
    };

    // `.legal` answers /tos and the other short addresses with permanent
    // redirects, and serves robots.txt and sitemap.xml; see docs/legal.md.
    let assets = anubis::spa::Assets::new(dir)
        .expect("SPA_DIR must point at a built frontend (yarn build)")
        .reserve("/account")
        .legal(documents, &config.app_url);
    app.fallback_service(assets.into_service())
}

/// The frontend build's source maps, when this process is told where they are.
///
/// # Panics
/// Panics when `SOURCE_MAPS_DIR` names a directory that cannot be read, which
/// is a deployment that shipped without its build's maps.
fn source_maps(config: &AppConfig) -> reporting::SourceMaps {
    let Some(directory) = &config.source_maps_dir else {
        return reporting::SourceMaps::none();
    };
    reporting::SourceMaps::open(directory)
        .expect("SOURCE_MAPS_DIR must point at the frontend build's source maps (yarn build)")
}

/// Records the version this process was built with, posting `release.live` the first time.
///
/// Only the first boot of a version announces it, so instances booting
/// together, and an old one restarting mid-rollout, post nothing. The starter
/// announces its crate's version, so a release is news only when that
/// version moves: bump it with each release, or pass the version file your
/// release writes (`include_str!`) instead. A version
/// that cannot be recorded is logged rather than stopping the boot: the
/// announcement is news, not something the application needs to serve.
async fn announce_release(pool: &db::DbPool) {
    let recorded = match pool.get().await {
        Ok(mut connection) => {
            anubis::staff_channels::announce_release(&mut connection, env!("CARGO_PKG_VERSION"))
                .await
                .map_err(|error| error.to_string())
        }
        Err(error) => Err(error.to_string()),
    };
    if let Err(error) = recorded {
        tracing::error!(
            error.message = %error,
            "the release could not be recorded: {{error.message}}",
        );
    }
}

/// Builds the background job worker this process runs.
///
/// Registering a job is the whole of the wiring: it subscribes the worker to
/// that job's queue and captures whatever the handler needs. Nine jobs are
/// the framework's own: outgoing webhook delivery, the notification ping, the
/// two halves of the Stripe subscription lifecycle, the wallet's
/// auto-recharge, the daily credentials check, filing error reports and user
/// reports, and posting to the staff channels. The application's are
/// registered by `register_jobs`, which is where a scaffolded job lands.
fn worker(
    pool: &anubis::db::DbPool,
    plans: PlanSet,
    config: &AppConfig,
    channels: anubis::realtime::Channels,
    webhook_options: &anubis::webhooks::Options,
    credentials: &Credentials,
    staff_channels: StaffChannels,
) -> anubis::jobs::Worker {
    let deliverer =
        anubis::webhooks::Deliverer::with_options(pool.clone(), config, webhook_options);
    let reconciler = anubis::billing::Reconciler::new(pool.clone(), plans, credentials);
    let seats = reconciler.clone();
    let recharger = reconciler.clone();
    // A notification commits with the write that caused it; this is what tells
    // the recipient's browser to refetch once that commit has happened.
    let pinger = anubis::notifications::Pinger::new(channels);
    let checked = credentials.clone();
    let tracker = reporting::github::GitHub::new(Arc::new(credentials.clone()));
    let filer = reporting::Filer::new(pool.clone(), Arc::new(tracker), "Anubis starter");
    let user_report_filer = filer.clone();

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
        })
        // Once a day every stored credential that declares a check is checked,
        // and operators are warned 14, 7, and 1 days before an expiry.
        .register(move |job: anubis::credentials::CheckCredentials| {
            let credentials = checked.clone();
            async move { credentials.run_checks(job).await }
        })
        // A new fault becomes one GitHub issue, with the token the store holds.
        .register(move |job: reporting::FileErrorReport| {
            let filer = filer.clone();
            async move { filer.file(job).await }
        })
        // And every feedback or bug report becomes an issue of its own.
        .register(move |job: reporting::FileUserReport| {
            let filer = user_report_filer.clone();
            async move { filer.file_user_report(job).await }
        })
        // An event a staff channel subscribes to becomes a Slack or Discord
        // message, paced to the service and a burst folded into one summary.
        .register(move |job: anubis::staff_channels::DeliverStaffChannel| {
            let staff_channels = staff_channels.clone();
            async move { staff_channels.deliver(job).await }
        });

    register_jobs(pool, worker).build()
}
