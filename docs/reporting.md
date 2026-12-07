# Error reporting

`anubis::reporting` turns an application's own failures into issues in a tracker, **one issue per fault** however often the fault recurs. A `500`, a panic, an `ERROR` log line, a browser that crashed rendering a page, and a background task that fell over all become a `Report`; every report is counted against a fingerprint in the `error_reports` table; and a fingerprint is filed once, by a durable job, through a `Tracker` the application configures. GitHub issues is the tracker the framework ships.

People write in through the same tracker: feedback and bug reports, kept in `user_reports` and each filed as an issue of its own (see [Feedback and bug reports](#feedback-and-bug-reports)).

Nothing here can make a failure worse. Reporting a fault never blocks, never fails the request that hit it, and never calls the tracker on a request path.

## The pieces

| Piece | What it does |
|---|---|
| `Report` | One occurrence: a source, a kind, a one-line summary, a signature, an optional subject, facts, and a detail. **Redacted and clipped as it is built**, so no unmasked text can reach the database or the tracker. |
| `record(connection, &report)` | Counts the occurrence and, in the same transaction, queues the filing job when one is due. |
| `Reporter` / `Inbox` | A cheap, non-blocking handle for code that cannot await (a panic hook, a tracing layer), and the task that drains it into `record`. |
| `Filer` | Runs `FileErrorReport` jobs against a `Tracker`. |
| `Tracker` | The seam: where issues go. Four calls: create, find an open issue carrying a fingerprint, ask whether one is open, comment. |
| `github::GitHub` | The GitHub implementation, over the REST API, asking a `Credentials` for its token on every call. |
| `ErrorLayer`, `install_panic_hook`, `instrument` | Capture: every `ERROR` event, every panic, and every `500` that logged no cause. |
| `router`, `Intake` | The routes browsers and people report through, under `/reporting`. |
| `SourceMaps` | The frontend build's source maps, which turn a browser's stack back into source before it is fingerprinted. |
| `turnstile::Turnstile` | Verifies the Cloudflare Turnstile token a report from someone not signed in carries. |
| `submit_user_report`, `FileUserReport` | Stores a person's report and files it as an issue of its own. |

## Wiring an application

```rust
use anubis::reporting::{self, Filer, FileErrorReport, Reporter, Source};

// First thing in main: reports wait in the reporter until the pool exists.
let (reporter, inbox) = Reporter::new(Source::Server);
anubis::telemetry::init_with_reporting(&config, &reporter)?;
reporting::install_panic_hook(reporter.clone());

// Once the pool exists.
tokio::spawn(inbox.run(pool.clone(), shutdown));
let app = reporting::instrument(app, reporter.clone());

// The routes a browser reports its faults through, and people their reports.
let intake = reporting::Intake::builder(pool.clone(), &credentials, &rate_limit)
    .source_maps(reporting::SourceMaps::open(&source_maps_dir)?)
    .build();
let app = app.nest("/reporting", reporting::router(intake));

// On the job worker of the one process that files.
let filer = Filer::new(pool.clone(), Arc::new(reporting::github::GitHub::new(credentials)), "My product");
let user_report_filer = filer.clone();
worker
    .register(move |job: FileErrorReport| {
        let filer = filer.clone();
        async move { filer.file(job).await }
    })
    .register(move |job: FileUserReport| {
        let filer = user_report_filer.clone();
        async move { filer.file_user_report(job).await }
    })
```

`credentials` implements `github::Credentials`: hand out a `Target` (a repository and a token) per call, and record how the token fared. [`anubis::credentials::Credentials`](credentials.md) is one: it hands out `REPORTING_GITHUB_REPOSITORY` and `REPORTING_GITHUB_TOKEN` as an operator stored them, and records every answer against the token, so a token GitHub refuses warns operators the first time and shows on the settings screen with GitHub's words. Its daily check reads the repository and takes the token's expiry from GitHub's answer. An application that configures one token at boot instead uses `github::Fixed`. A process doing background work of its own creates its reporter with `Source::Worker`, records its faults, and need not register the filer: the filing job runs wherever a worker registered it.

## What is captured

- **`ERROR` events.** The framework's convention is to log a failure's cause where it happens and answer a generic `500`, so the log line is the report. The event's message template is the stable part (templates are written with escaped placeholders, `"failed: {{error.message}}"`), so the signature is the template plus the event's `error.message` (or `error`) field, normalized. The report carries the event's fields and the request span's method, path and request id.
- **Panics**, anywhere in the process, with their location, their message, and a backtrace captured regardless of `RUST_BACKTRACE`. The previous hook still runs.
- **A `500` nobody logged.** `instrument` remembers which requests logged an error and reports a `500` itself only when none did, under the matched route rather than the path. It also answers a panicking handler with the framework's `500` rather than a dropped connection.
- **Anything an application reports itself**, with `Reporter::report` or `record`.

The layer ignores the `anubis::reporting` target and the job worker's lines about `FileErrorReport` and `FileUserReport`, so a tracker outage never files issues about failing to file issues.

## A browser's faults

The browser half is two pieces: the error reporter in `@jalapenolabs/anubis`, and `POST /reporting/errors`, which records what it sends as `Source::Browser` reports, filed like any other.

### In the browser

```ts
import { ErrorReportingBoundary, createAnubisApi, createErrorReporter } from '@jalapenolabs/anubis'

export const errorReporter = createErrorReporter({ version: import.meta.env.VITE_APP_VERSION })
errorReporter.install()

export const api = createAnubisApi({ hooks: errorReporter.hooks })
const appClient = ky.create({ prefix: '/account/', hooks: errorReporter.hooks })

<ErrorReportingBoundary reporter={errorReporter} fallback={<CrashScreen />}>
  <App />
</ErrorReportingBoundary>
```

| Captured | By |
|---|---|
| An error nothing caught | `install()`, on `window`'s `error` event |
| A rejected promise nothing handled | `install()`, on `unhandledrejection` |
| A render that failed | `ErrorReportingBoundary`, with React's component stack |
| An API call answered with a `5xx` | `hooks`, a ky `afterResponse` hook on every client it is given |

Each report carries the page's **path, never its query or fragment** (a reset link or a consent request carries a token there), the version the build was stamped with, and the error's message and stack. A page load sends each fault once and at most ten reports in all (`MAX_REPORTS_PER_PAGE_LOAD`, a third of the endpoint's hourly budget), with `fetch`'s `keepalive` so a report outlives a page that is closing. Sending never throws and never retries. Left out before anything is sent:

- A cross-origin `Script error.`, which the browser strips of everything, and `ResizeObserver loop` notices, which are the browser's.
- An error whose first frame is a browser extension's (`chrome-extension://`, `moz-extension://`, and Safari's).
- **A `5xx` carrying `x-request-id`.** The application answered it, so its server either reported the cause itself or answered on purpose (billing switched off, load shed); a browser issue would be the same fault twice, or a fault that is none. A `5xx` without one is something only the browser saw: a proxy's `502`, a gateway's `504`. Cross-origin, CORS exposes the header so the rule holds there too.
- A rejected `HTTPError` for a `5xx`, which the request hook already sent, and anything to the reporting routes themselves.
- Whatever the application's own `ignore` option says.

### On the server

`POST /reporting/errors` takes a report from any browser, signed in or not, under the `ErrorReports` budget (thirty an hour per client) and a 64 KiB body. It reads the browser from the request's `User-Agent` and, when the browser is signed in, names the account by its id under `Account`, never its address. It answers `202` whether the report was counted, filed, or dropped by a bound below: a browser does nothing with the difference, and a stranger probing which faults exist learns nothing from it.

| Kind | Fingerprinted on |
|---|---|
| `browser.error`, `browser.rejection`, `browser.render` | The message and the first three frames of the stack, **after** the stack is mapped back to source and written one way whichever browser sent it |
| `browser.request` | The method and the path, normalized, so a route over many ids is one fault and the `5xx` statuses one family |

**A fault nobody has seen is bounded twice.** Every new fingerprint is a row and may become an issue, and the hourly ceiling of ten issues is shared with the server's own faults, so a stranger inventing stacks must never be able to take it. A known fault is always counted. A new one is recorded only while its client has introduced fewer than three this hour (`Budget::NewErrorReports`) and every browser together fewer than five (`MAX_NEW_BROWSER_FAULTS`, read with `new_since`): half the ceiling, so the server always keeps the other half. The window cap is checked before the insert rather than under a lock, so reports arriving together can pass it by a few. A genuine breakage with more distinct faults than that is heard in the next hour.

### Readable stacks without publishing source maps

A minified frame names `index-1a2b3c.js`, line 1, column 48213, and a function called `Xe`: nothing anyone can read, and a new fingerprint with every build. So the build keeps its maps and the server reads them:

1. `anubisSourceMaps()` from `@jalapenolabs/anubis/vite` sets `build.sourcemap` to `'hidden'` (the bundle names no map, so a browser never asks for one), then moves every `.map` the build wrote out of `dist/` into `sourcemaps/` beside it, keeping its relative path. Nothing serves that directory, so the application's source is never published with its bundle.
2. The server is told where they are with `SOURCE_MAPS_DIR`, and `SourceMaps::open` indexes them once at boot by the name of the script each describes. A frame is looked up by its script's **file name**, in that index only, so nothing a browser sends becomes a path on the server, and an extension's frame is never looked up.
3. Each frame the maps know is rewritten as `at src/pages/Settings.tsx:42:7` before the report is fingerprinted. A mapped frame names no function: the name a map holds at a position is the identifier written there (`Error`, for a `throw new Error(..)`), not the function the frame is in. Only a source's path, line, and column leave a map; its `sourcesContent` stays on the server.

A frame the maps cannot place (a browser still running the previous deploy's bundle, a deployment without `SOURCE_MAPS_DIR`) is filed as the browser sent it, its function name left out of the fingerprint because a minified name changes with every build, and so is a bundle's build hash wherever a signature still names one (`index-Dosbp4Bq.js`, base64 rather than the hex normalizing masks), a lazy chunk that failed to load included. Every URL's query is dropped from the message and the stack before anything reads them. Parsing a map is CPU work and the stack is a stranger's, so it runs off the async runtime, one stack looks up at most six scripts (`MAX_SCRIPTS_PER_STACK`), and at most 32 parsed maps are kept, the least recently used let go first. A parser that panics leaves the stack filed as sent.

In development Vite serves unbundled modules, so the stacks are already readable and nothing is mapped.

## Feedback and bug reports

`POST /reporting/user-reports` takes what a person writes: `{ "kind": "feedback" | "bug", "message", "page", "version", "email", "turnstile_token" }`, at most 5,000 characters of message (`USER_REPORT_LIMIT`), under the `UserReports` budget (ten an hour per client). It answers `202` with the report's id. In `@jalapenolabs/anubis` it is `api.sendUserReport(..)`; the starter's account menu opens a form for it.

| Who sends it | Then |
|---|---|
| A signed-in account | The report is the account's, and a reply goes to the account's own address. No Turnstile |
| Someone not signed in | The report must carry a Cloudflare Turnstile token, verified with the `TURNSTILE_SECRET_KEY` the credentials store holds before anything is stored. `email`, when given, is where a reply goes |

Every refusal carries a code a form branches on: `turnstile_required` (`400`, no token), `turnstile_failed` (`400`, Cloudflare refused the token), `turnstile_unavailable` (`503`, Cloudflare could not be asked or refused the secret itself), and `turnstile_unconfigured` (`503`, no secret is stored, so only accounts may report). **Turnstile fails closed**: whatever stops a token being verified refuses the report, and a signed-in report never depends on it. An account still on an operator's temporary password reports as someone not signed in, so the form stays the way such a person says they are stuck.

| Where | What it holds |
|---|---|
| `user_reports` | What they wrote, as they wrote it; the page, the version, and the browser; the account, or the address someone not signed in left |
| The issue | What they wrote, redacted, in a block that cannot be closed early; the page, the version, the browser; the account's id. **Never an address** |
| The staff channels | `user_report.submitted`, with the message, the page, the version, and the account's id, redacted as every message is |

`submit_user_report` stores a report, queues its `FileUserReport`, and emits `user_report.submitted`, in one transaction, and is a library call too: an application with a form of its own calls it after its own checks. Each report becomes an issue of its own, labelled `bug` or `feedback`; nothing is deduplicated, because two people writing about one problem have told the team two things. Filing runs on its own `user_reports` queue, so a worker wired before user reports existed leaves them waiting rather than dead-lettering them, and follows a fault's rules, with `filed` for `open`: nothing configured is `unconfigured` (the report is kept, and was announced), a refusal is `failed` with the tracker's words, and an outage fails the job, which tries twenty times, about seven hours, because no later occurrence will file the report again. A job that runs out sits in `dead_jobs` with its row still `queued`. The job marks the row `create_unconfirmed` before it asks, and a later attempt searches for an open issue carrying the report's id before creating, as a fault's filing searches for its fingerprint. `recent_user_reports` reads the latest for an operator's screen.

### Turnstile

| Credential | Kind | What |
|---|---|---|
| `TURNSTILE_SITE_KEY` | Public setting | The widget's site key, served to browsers at `/platform/public-settings` |
| `TURNSTILE_SECRET_KEY` | Secret | What a token is verified with. Its check asks Cloudflare with a token that can never pass: a good secret is refused for the token, a bad one for itself |

A secret Cloudflare refuses in use is recorded against the credential, which warns operators the first time, exactly as a refused GitHub token is. Cloudflare's [test keys](https://developers.cloudflare.com/turnstile/troubleshooting/testing/) (`1x0000000000000000000000000000000AA` always passes) stand in during development.

A page rendering the widget loads Cloudflare's script and frame, which the content security policy refuses until the deployment names them: `CSP_ALLOWED_SOURCES="script-src https://challenges.cloudflare.com; frame-src https://challenges.cloudflare.com"` (see [server.md](server.md#extending-it)). The starter's form is for signed-in accounts and renders no widget.

## One issue per fault

A fingerprint is SHA-256 over the source, the kind, the subject, and the normalized signature, length-prefixed, sixteen hex characters. Normalization masks uuids (`<id>`), hex runs of eight or more (`<hash>`, which covers a bundle hash that changes every deploy) and digit runs (`<n>`). A subject is hashed as written: it is for a fault that is a different problem on each of several things, such as one credential out of several that a vendor refused.

| What happens | Then |
|---|---|
| A fault nobody has seen | A filing job is queued in the transaction that counts it |
| It recurs while its issue is open | It is counted; nothing else |
| An hour since the issue was last checked | The next occurrence queues a recheck. Still open: one comment with the occurrences since it last heard. Closed: a fresh issue naming the closed one. Closed issues are never reopened |
| The tracker is unavailable | The job fails and the queue retries it, three attempts |
| The tracker refuses | Recorded on the row with the tracker's words; retried by a later occurrence after fifteen minutes |
| Nothing is configured | Recorded as `unconfigured`; faults are still counted |
| Ten issues already filed this hour | Withheld and counted, under an advisory lock so a burst cannot all pass one count |

Counting is an upsert under the row's lock, so a burst of a new fault files once. A filing marks the row `create_unconfirmed` before the request goes out, and a later attempt that sees it searches the tracker for an open issue carrying the fingerprint in its body before creating, adopting what it finds.

## In the staff channels

A filing that opens an issue (a new fault, or one back after its issue was closed) posts `error_report.filed` to the [staff channels](staff-channels.md) that subscribe to it, linking to the issue, and the hourly recheck that tells an open issue how often its fault happened since posts `error_report.recurring` with the count. Each is written in the transaction that records the filing or the count, so a filing recorded is a filing announced, once. Both follow the tracker: a deployment with no tracker configured counts faults and posts nothing about them.

## Redaction

Every text a report holds passes through `reporting::redact` as it is built: credential headers, bearer and basic credentials, secret-named fields in a query or JSON, credentials in a URL, vendor key shapes (`ghp_`, `github_pat_`, `sk-ant-`, `sk-`, `AIza`, `xox`, `AKIA`), JSON web tokens, PEM private keys, and every email address. Issue bodies render every value as a code span or a fenced block that cannot be escaped, so nothing a failure said renders as markdown or mentions anybody.

## GitHub

A fine-grained personal access token scoped to one repository with **Issues: read and write** is all `GitHub` needs. Every request pins API version `2022-11-28`. A `401`, a `404`, a `410`, and a `403` without a spent rate limit are refusals, in words an operator can act on; a `5xx`, a `429`, and a rate-limited `403` are outages the queue retries. Only a refusal of the token itself (the `401` and the `403`) is recorded against it through `Credentials::record`, with every write GitHub accepts, naming the token used so a token replaced in between is neither blamed nor credited. `GitHub::with_api_root` points it at GitHub Enterprise or at a test's fake.

## The rate limit budgets

| Budget | Per client | On |
|---|---|---|
| `ErrorReports` | 30 an hour | `POST /reporting/errors` |
| `NewErrorReports` | 3 an hour | A browser fault nobody has seen, charged by the handler alone |
| `UserReports` | 10 an hour | `POST /reporting/user-reports` |

An application serving an endpoint of its own for browser reports bounds new fingerprints the same way, with `reporting::seen` and `reporting::new_since`.

## Migrations

`error_reports` and `user_reports` are framework tables, applied by `run_pending_migrations`. The framework's migrations and an application's share one version table, so a framework migration's version must never equal any application migration's version.
