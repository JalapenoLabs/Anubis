# Architecture

Anubis is a Rust-first SaaS framework modeled on Bullet Train's developer experience: teams-first multi-tenancy, roles and permissions, an auto-generated versioned REST API, and a Super Scaffolding style code generator. The stack is a Rust backend with a React SPA frontend.

Everything Bullet Train does at runtime through Rails reflection, Anubis does at codegen time. After a scaffold runs, `cargo check` and `tsc` prove the whole stack links end to end. That compile-time guarantee is the core advantage of this stack.

## Backend

| Concern | Choice | Notes |
|---|---|---|
| Language | Rust (pinned toolchain) | World-class, idiomatic Rust throughout |
| Async runtime | tokio | The entire backend is async |
| Web framework | Axum | Maintained by the tokio team; sits on hyper + tower |
| Middleware | tower / tower-http | Sessions, auth guards, per-client rate limits, request ids, tracing, security headers, opt-in CORS. See [server.md](server.md) |
| ORM | Diesel + diesel-async | Fully compile-time typed queries against a generated `schema.rs`; no SQL strings, no runtime query surprises |
| Database | PostgreSQL (required, pinned version) | System of record for everything, including jobs, and sessions by default |
| Sessions | Postgres by default, Redis with `SESSION_STORE=redis` | An opaque token in a cookie, only its hash at rest, behaving identically in either store. See [sessions.md](sessions.md) |
| Realtime channels | Server-Sent Events at `/realtime`, session-authenticated | Team- and user-scoped channels carrying payloads and ids, published from handlers and jobs, resumed with `Last-Event-ID` from a bounded replay log; applications serve streams of their own with `Channels::stream`. See [realtime.md](realtime.md) |
| Realtime + sessions | Redis (optional) | Set `REDIS_URL` and the event sequence, the replay buffers, and the fanout move into Redis, so a publish reaches every instance's streams and a client resumes on any instance; unset, all three live in process. `SESSION_STORE=redis` keeps sessions there too, which is when it must persist. Never the system of record |
| Background jobs | Postgres-backed queue | Enqueue commits in the same transaction as the domain write that caused it. At-least-once, retried on a widening backoff, then dead-lettered. See [jobs.md](jobs.md) |
| Notifications | Postgres rows, plus a realtime ping | One row per person told about one thing, written on the caller's connection so it commits with the change it announces. The bell refetches on the ping. See [notifications.md](notifications.md) |
| Audit log | Append-only Postgres rows | One row per recorded act, written on the caller's connection so it commits with the write that caused it. Framework surfaces record themselves, and scaffolded models ride the seams webhooks emit from. See [audit.md](audit.md) |
| Legal documents and consent | `config/legal.yml`, append-only Postgres rows, a gate in the account extractor | One acceptance row per document per version with its origin, a cookie decision tied to the account, and `403` on every signed-in route until a new version is accepted. See [legal.md](legal.md) |
| Passwords | argon2id | |
| Abuse limits | In-process GCRA, per client and per email recipient | Budgets on the auth endpoints, answering `429` with `Retry-After`. Bounded memory, no Redis, and therefore per instance. See [api.md](api.md#rate-limiting) |
| Secrets at rest | AES-256-GCM (`aes-gcm`, pure Rust) | For secrets the app must read back, such as TOTP seeds and stored credentials; everything else is hashed. Keyed by `ANUBIS_SECRET_KEY` (base64, 32 bytes), required in production, with a public development fallback that warns at startup |
| Credentials | Postgres rows, sealed, read from memory | Stripe's keys, the mail relay, sign-in providers, the GitHub token, and the application's own, replaced by an operator with no restart: every process listens on Postgres `NOTIFY` and reloads. See [credentials.md](credentials.md) |
| OAuth / SSO | OpenID Connect (`openidconnect` crate, reqwest + rustls, no native TLS) | Authorization code with PKCE, server-side state and nonce. Google ships; a provider is enabled by two environment variables, and the sign-in page renders whichever `GET /auth/oauth/providers` reports. `anubis scaffold oauth <provider>` prints that setup and writes nothing. See [api.md](api.md#oauth-sign-in) |
| Connected clients | An OAuth 2.1 authorization server built on the framework's token discipline, and `rmcp` for the MCP protocol layer | Claude Code, Claude Desktop, and Codex connect as a person: metadata documents or bounded registration, PKCE, a consent screen, rotating refresh tokens, and tools the application registers. A program with no browser signs in with a device code (RFC 8628) through the same consent screen. See [oauth-server.md](oauth-server.md) and [mcp.md](mcp.md) |
| Outgoing email | SMTP via `lettre` (tokio + rustls, no native TLS) | One `Mailer` service with log, test, and SMTP backends; `Mailer::from_credentials` delivers through the relay an operator stored, and the log while there is none. See [email.md](email.md) |
| Observability | tracing | Structured events with named properties |
| Staff channels | Postgres rows, posted by a background job, addresses sealed in the credentials store | Slack and Discord channels an operator points the deployment's events at, each choosing its own from a registry the framework and the application declare into; paced to each service, a burst folded into one summary, every message redacted. See [staff-channels.md](staff-channels.md) |
| Error reporting | `error_reports` and `user_reports` rows, filed by background jobs | Every `ERROR` event, panic, and unexplained `500`, and every fault a browser posts to `/reporting/errors` (its stack mapped back to source through maps nothing serves), becomes a redacted report counted against a fingerprint, and each fingerprint is filed once as an issue through a tracker the application configures; GitHub ships. Feedback and bug reports people write are filed as issues of their own, strangers' behind Cloudflare Turnstile. See [reporting.md](reporting.md) |
| Errors | Canonical error structs in the framework library; `eyre`/`anyhow` style results allowed in generated application code | Follows the Rust guidelines in force at Jalapeno Labs |

### Migrations at boot

An application applies the framework's embedded migrations and then its own, both at startup, so a freshly stamped app migrates itself on first start and a deploy carries its schema with it.

Applying takes a Postgres advisory lock over one fixed key, held for the length of the pass. Two instances booting at the same moment is the ordinary case, not the exotic one, and without the lock they race in Postgres' catalog: the loser fails a `CREATE TABLE` with a unique violation on `pg_type_typname_nsp_index`, which reads like nothing to do with migrations. With it, the second waits and then finds nothing pending. See [testing.md](testing.md#concurrent-migrations).

### Secrets at rest and key rotation

`ANUBIS_SECRET_KEY` is base64 for exactly 32 random bytes. `anubis secret generate` prints one, and `anubis doctor` warns when the variable is unset (the public development key is in use) and fails when it holds something that cannot be a key.

A rotation keeps the old key readable while everything is sealed again under the new one. Deploy the new key with the old one as `ANUBIS_PREVIOUS_SECRET_KEY`, which is tried when the current key does not open a value; run `anubis secret rotate`, which seals every stored value again under the new key; then drop the previous key. The steps are in [credentials.md](credentials.md#rotating-anubis_secret_key).

Replacing the key without keeping the old one is a one-way door: every value sealed under it stops opening, which is what makes stolen ciphertext worthless the moment the key is replaced. TOTP enrollments are discarded and those users enroll a second factor again, and every stored credential is set again.

## Frontend

| Concern | Choice |
|---|---|
| Framework | React SPA (client-side rendered), Vite + SWC, TypeScript |
| UI components | HeroUI (pinned to the v2.8 line; the v3 major requires React 19 and a new component API, so migrating is a deliberate decision tracked in GitHub issues) + Jalapeno Labs UI Kit |
| Styling | TailwindCSS, themed via the Jalapeno Labs Brand package |
| State | Redux Toolkit |
| Routing | React Router with a central `UrlTree` |
| Data fetching | ky + SWR |
| Forms | react-hook-form + zod resolvers |
| i18n | i18next, per-model locale files emitted by the scaffolder |
| Unit and component tests | Vitest, with Testing Library over happy-dom. See [testing.md](testing.md#frontend-tests) |
| E2E tests | Playwright |

### The application shell

`frontend/src/components/AppShell.tsx` is the signed-in frame: a HeroUI `Navbar`, the breadcrumb trail, the page, and the site footer that every layout carries ([legal.md](legal.md)). It follows HeroUI's collapse pattern. The bar keeps what a phone still needs at a tap, namely the brand, the team switcher, the notification bell, and the account menu; only the page links collapse, into a `NavbarMenu` a `NavbarMenuToggle` opens below `lg`. The menu mounts directly after the bar rather than at the end of the document, so its links follow the bar in tab and reading order, and Escape closes it. The bar, the page column, and the footer narrow together, so the brand, the page heading, and the footer's text share one left edge at every width. The team switcher and the account menu are capped at the screen's width less a gutter, and an entry too long for that (an organization name, the signed-in address) is cut short rather than widening the page.

**Both navigations render from one list.** The shell builds a `navLinks` array of `{ to, label }` and maps it twice, once into `NavbarItem`s the bar shows from `lg` up and once into `NavbarMenuItem`s the menu shows. The `// 🐺 anubis:nav` anchor closes that array, so `anubis scaffold model` adds a screen by inserting a single entry and both surfaces pick it up. An application adding a link by hand writes it in the same array, never in the JSX. A link needing the selected team is pushed after the anchor, because a scaffolded model never needs one and the team-scoped screens come last. A shell that still writes its links as JSX, with the anchor as a JSX comment between them, is refused by `anubis scaffold model` with the move spelled out, because the entry it writes is an object literal.

The breadcrumb trail keeps each separator with the crumb it introduces and cuts a name wider than the screen short; the page heading below it carries the full name.

Route guards preserve where the user was headed. When the auth guard turns a signed-out visitor away, it sends them to `/sign-in?next=<path>`, and the guest guard returns them to that path the moment a session exists. The destination rides in the query string because the flow that needs it most, an invitation link opened from an email, is a cold page load that router state would not survive. Every destination passes through `sanitizeDestination` in the app's `urls.ts`, which accepts root-relative paths only, so the parameter cannot become an open redirect.

## Packaging

One Rust crate, one npm package, one monorepo.

- `anubis/` is a single Cargo package. It is both the framework library and the `anubis` CLI binary (`cargo install anubis-framework` provides the CLI). The package publishes as `anubis-framework`, because an unrelated crate holds the plain name on crates.io; the library, the binary, and the dependency line an application writes are all `anubis`, through Cargo's dependency renaming (`anubis = { package = "anubis-framework", version = "..." }`). See [ci.md](ci.md#the-crate-name). It declares no cargo features: webhooks, jobs, realtime, and billing are all part of the library, and each one costs nothing until an application mounts it. Features are reserved for the day a subsystem carries a dependency an application should be able to refuse; every feature would otherwise be an additive one that is always on.
- `frontend/` is a single npm package (`@jalapenolabs/anubis`). It ships the app shell (nav, breadcrumbs, team switcher, settings pages), the field component library, the auth pages, and the generated-client runtime. Tree shaking keeps consuming apps lean.
- `starter/` is the template that `anubis new <name>` stamps out. It is deliberately thin: config, composition, and the application's own domain code. Framework behavior lives in the crate and the npm package so upgrades are version bumps, not template merges. The starter doubles as the host app that keeps the scaffolding templates compiling in CI.
- `docs/` holds one document per decision category.

The crate and the npm package are published, not consumed from git, and they ship together from one tag under one version. A stamped application therefore pins `anubis` and `@jalapenolabs/anubis` at that one version, and upgrades by bumping them. The starter is vendored into the crate at publish time, because `anubis new` stamps from a template embedded in the binary and `cargo package` reaches nothing above `anubis/`. See [ci.md](ci.md#releases).

Bullet Train's most-cited long-term cost is merging upstream starter changes after customization. Anubis avoids that cost structurally by keeping the starter thin and shipping everything else as versioned dependencies.

## The contract pipeline

The API contract flows in one direction, from Rust to TypeScript:

1. Handlers and serializers register with utoipa, producing an OpenAPI 3.1 document. The application owns that document: its `lib.rs` declares the version's identity and merges the framework's half and one line per scaffolded model into it.
2. The application's binary exports the merged document (`<binary> openapi`), and `anubis client generate-ts --from <file>` turns it into TypeScript types and ky route functions in house style.
3. Application code consumes those functions through SWR hooks.

Scaffolding a model or field changes the document, so the export and the generation run again; anything the frontend must update surfaces as a TypeScript compile error. CI runs both and fails on a diff, for the framework's own client and for the starter's.

## Deployment

A production deployment is one Rust binary serving the API and the built SPA, PostgreSQL, and optionally Redis (for realtime fanout across instances, and for sessions when `SESSION_STORE=redis`), with small Docker images and versions pinned everywhere.

The binary boots through `anubis::server::serve`, which is where production behavior lives: liveness at `/healthz` and readiness at `/readyz`, a request id on every response, one log event per request, a per-request timeout, security headers, opt-in CORS, and a bounded drain on `SIGTERM`. An application's `main` composes routers and calls it once. See [server.md](server.md).

`SPA_DIR` points the binary at the frontend's build output and is the whole switch:

```sh
yarn workspace anubis-starter-frontend build
SPA_DIR=starter/frontend/dist cargo run -p anubis-starter
```

The assets mount as the router's fallback, so the API keeps precedence without a route list: every path a mounted router claims is answered by that router, and everything else resolves to the SPA. Files under `assets/` carry content hashes, so they are served with a one-year `immutable` `Cache-Control`; `index.html`, which names them, is served with `no-cache`, so a deploy is live on the next page load. Any other path serves `index.html` too, which is what makes a cold load of a client-side route work.

Paths under the framework's own prefixes (`/.well-known`, `/account`, `/api`, `/auth`, `/billing`, `/developers`, `/mcp`, `/oauth`, `/platform`, `/realtime`, `/tenancy`, `/users`, `/webhooks`) are the exception: an unmatched path there answers the API's JSON `404` rather than the SPA, because HTML with a `200` turns a routing mistake into a parse error far from its cause. `/account` is on that list because the framework serves the notification inbox there, and it is where an application mounts its own account routes. Applications reserve any further prefixes of their own the same way.

Leaving `SPA_DIR` unset serves the API alone, which is both the development default (Vite owns the browser there) and a supported production shape for a frontend hosted on a CDN. Production logs a warning when it is unset. When it is set, the directory is validated at startup, so a deploy that shipped without a build fails immediately instead of at the first page load.

Everything the server sends is compressed on the way out, brotli or gzip by negotiation: the bundle a cold load pulls and the JSON a running application answers with alike. See [server.md](server.md#compression).

### The image

Every application ships a `Dockerfile`, stamped alongside it by `anubis new`. Three stages: the Rust build, the frontend build, and a runtime that holds the binary, the bundle and its source maps, and nothing else.

That runtime is Debian slim, and it needs no libraries, because the binary needs none. Diesel speaks the Postgres wire protocol in Rust rather than through `libpq`, TLS is rustls with its root certificates compiled in rather than OpenSSL against a system trust store, and the migrations and `config/*.yml` are compiled into the binary too. What remains to copy is one executable, one directory of static files, and the build's source maps beside it rather than in it, run as a non-root user, with a healthcheck on `/healthz` and `SIGTERM` reaching the server as PID 1.

The starter measures about 128MB: 79MB of Debian, 29MB of binary, 14MB of curl for the healthcheck, 1MB of frontend bundle, and 6MB of the bundle's source maps, which nothing serves and error reports read. Distroless would take off perhaps 50MB along with the shell an incident wants and the only client a container healthcheck could run, which is the trade this base declines.

The two build stages pin their toolchains to the versions the rest of the repository pins, and a test fails the build when a bump misses one. Both use BuildKit cache mounts, the Rust stage for the crate registry and the target directory, the Node stage for Yarn's global cache. A source-only change then recompiles one crate instead of the whole graph, and a dependency bump re-fetches one package instead of a thousand. A runner with a cold cache pays the full build, which is the honest trade against the dummy-crate trick and its stale fingerprints.

The `docker build` and `docker run` lines are in the stamped application's README.

## Roadmap

The scaffolder stamps out patterns, so the patterns are hand-built and stabilized first, then automated.

- **M1 Foundation**: monorepo layout, `anubis` crate skeleton, config, errors, tracing, auth (register, login, sessions, email verification, password reset), React shell with auth pages. A new app boots to a logged-in dashboard.
- **M2 Tenancy**: Organizations, Teams, Memberships, Invitations, Roles, the `roles.yml` compiler, ownership-chain guards, org/team switcher UI. See [tenancy.md](tenancy.md).
- **M3 API layer**: `/api/v1` structure, platform applications and bearer tokens, OpenAPI generation, the TypeScript client pipeline. See [api.md](api.md).
- **M4 Scaffolding**: the `anubis` CLI generators, the field component library, `scaffold model` and `scaffold field` end to end with generated tests. See [scaffolding.md](scaffolding.md).
- **M5 Ecosystem**: outgoing and incoming webhooks, background jobs, realtime channels, billing, i18n polish, eject tooling. The job queue ships (see [jobs.md](jobs.md)), and so do realtime channels (see [realtime.md](realtime.md)), both halves of webhooks (see [webhooks.md](webhooks.md)), and the eject command (see [scaffolding.md](scaffolding.md#anubis-eject-the-ownership-escape-hatch)). Billing ships whole: plans in configuration, the Stripe client, subscriptions on the organization, the checkout and portal endpoints, the Stripe receiver and reconciliation that keep subscriptions current, hard and soft limits with per-seat pricing, and the billing screen (see [billing.md](billing.md)).

The newcomer path across all of it is [getting-started.md](getting-started.md), and [demo.md](demo.md) is the same ground at demo speed.
