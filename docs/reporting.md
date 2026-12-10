# Error reporting

`anubis::reporting` turns an application's own failures into issues in a tracker, **one issue per fault** however often the fault recurs. A `500`, a panic, an `ERROR` log line, a browser that crashed rendering a page, and a background task that fell over all become a `Report`; every report is counted against a fingerprint in the `error_reports` table; and a fingerprint is filed once, by a durable job, through a `Tracker` the application configures. GitHub issues is the tracker the framework ships.

People write in through the same tracker: feedback and bug reports, kept in `user_reports` and each filed as an issue of its own (see [Feedback and bug reports](#feedback-and-bug-reports)).

Nothing here can make a failure worse. Reporting a fault never blocks, never fails the request that hit it, and never calls the tracker on a request path.

## The pieces

| Piece | What it does |
|---|---|
| `Report` | One occurrence: a source, a kind, a one-line summary, a signature, an optional subject, facts, and a detail. **Redacted and clipped as it is built**, so no unmasked text can reach the database or the tracker. |
| `redact`, `register_secret_patterns`, `SecretPattern`, `Redaction` | The one redaction function, and the registry of secret patterns it reads: the framework's, plus the application's own (see [Redaction](#redaction)). |
| `record(connection, &report)` | Counts the occurrence and, in the same transaction, queues the filing job when one is due. |
| `Reporter` / `Inbox` | A cheap, non-blocking handle for code that cannot await (a panic hook, a tracing layer), and the task that drains it into `record`. `Reporter::with_fact` adds a fact to every report it files. |
| `Filer` | Runs `FileErrorReport` jobs against a `Tracker`. |
| `Tracker` | The seam: where issues go. Four calls: create, find an open issue carrying a fingerprint, ask whether one is open, comment. |
| `github::GitHub` | The GitHub implementation, over the REST API, asking a `Credentials` for its token on every call. |
| `ErrorLayer`, `install_panic_hook`, `instrument` | Capture: every `ERROR` event, every panic, and every `500` that logged no cause. |
| `report_as` | Files the faults of a router's requests under another source, as the MCP endpoints are. |
| `errors_router`, `user_reports_router`, `Intake` | The routes browsers and people report through, under `/reporting`, mountable apart. |
| `SourceMaps` | The frontend build's source maps, which turn a browser's stack back into source before it is fingerprinted. |
| `turnstile::Turnstile` | Verifies the Cloudflare Turnstile token a report from someone not signed in carries. |
| `submit_user_report`, `FileUserReport` | Stores a person's report and files it as an issue of its own. |

## Wiring an application

```rust
use anubis::reporting::{self, Filer, FileErrorReport, Reporter, SecretPattern, Source};

// First thing in main: reports wait in the reporter until the pool exists.
let (reporter, inbox) = Reporter::new(Source::Server);
// The secrets this application holds that the framework cannot know about.
// Every report, the request span's query, and every staff channel message
// masks them from here on.
reporting::register_secret_patterns([
    SecretPattern::prefixed("xkeysib-")?,
    SecretPattern::prefixed("https://hooks.example.com/services/")?,
    SecretPattern::field("x-ledger-key")?,
])?;
anubis::telemetry::init_with_reporting(&config, &reporter)?;
reporting::install_panic_hook(reporter.clone());

// Once the process knows what it is. Every clone carries these, the ones
// handed to telemetry and the panic hook above included.
let reporter = reporter
    .with_fact("Build", &build)
    .with_fact("Revision", &revision);

// Once the pool exists.
tokio::spawn(inbox.run(pool.clone(), shutdown));
let app = reporting::instrument(app, reporter.clone());

// The routes a browser reports its faults through, and people their reports.
// An application with a feedback system of its own mounts the first alone.
let intake = reporting::Intake::builder(pool.clone(), &credentials, &rate_limit)
    .source_maps(reporting::SourceMaps::open(&source_maps_dir)?)
    .server_build(&build)
    .kept_query_parameters(["tab", "next"])
    .inline_script_forbidden()
    .build();
let app = app.nest(
    "/reporting",
    reporting::errors_router(intake.clone()).merge(reporting::user_reports_router(intake)),
);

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

An application route that serves connected clients rather than browsers files its faults with the MCP endpoint's by passing through `reporting::report_as(router, Source::Mcp)` before it is merged.

`credentials` implements `github::Credentials`: hand out a `Target` (a repository and a token) per call, and record how the token fared. [`anubis::credentials::Credentials`](credentials.md) is one: it hands out `REPORTING_GITHUB_REPOSITORY` and `REPORTING_GITHUB_TOKEN` as an operator stored them, and records every answer against the token, so a token GitHub refuses warns operators the first time and shows on the settings screen with GitHub's words. Its daily check reads the repository and takes the token's expiry from GitHub's answer. An application that configures one token at boot instead uses `github::Fixed`. A process doing background work of its own creates its reporter with `Source::Worker` (or `Source::Egress` for a proxy carrying a sandbox's outbound requests), records its faults, and need not register the filer: the filing job runs wherever a worker registered it.

## Sources

A source says which half of the application noticed, and is half of every fingerprint, so a fault in two halves is two issues and each issue's title names its half.

| Source | Stored as | Reported by |
|---|---|---|
| `Server` | `server` | The process serving requests, and its jobs |
| `Browser` | `browser` | A browser, through an endpoint the application serves |
| `Worker` | `worker` | A process doing background work of its own |
| `Mcp` | `mcp` | A request to an MCP endpoint: a connected client acting for a person |
| `Egress` | `egress` | A proxy carrying a sandboxed process's outbound requests |

**A stored name never changes**, because every fingerprint recorded under it would move and every open fault would be filed again. `Source::parse` reads one back. The enum is non-exhaustive, so an application matching on it keeps a wildcard arm.

A reporter has one source, the process's. A request can name another: `reporting::report_as(router, source)` records the source on the request span, and every fault the request logs is filed under it, including a fault in a task the request spawned inside its span, and so is a `500` nobody explained. `anubis::mcp::router` marks both MCP endpoints so, outermost, which covers the bearer check, every tool, and every route a tool dispatches. A panic keeps the process's source, because the panic hook knows its thread and not its request. Marking routes moves the faults already counted under the server to new fingerprints, so each is filed once more, under its new source.

## What is captured

- **`ERROR` events.** The framework's convention is to log a failure's cause where it happens and answer a generic `500`, so the log line is the report. The event's message template is the stable part (templates are written with escaped placeholders, `"failed: {{error.message}}"`), so the signature is the template plus the event's `error.message` (or `error`) field, normalized. The report carries the request it happened in (below) and then the event's fields.
- **Panics**, anywhere in the process, with their location, their message, and a backtrace captured regardless of `RUST_BACKTRACE`. The previous hook still runs.
- **A `500` nobody logged.** `instrument` remembers which requests logged an error and reports a `500` itself only when none did, under the matched route rather than the path. It also answers a panicking handler with the framework's `500` rather than a dropped connection.
- **Anything an application reports itself**, with `Reporter::report` or `record`.

The layer ignores the `anubis::reporting` target and the job worker's lines about `FileErrorReport` and `FileUserReport`, so a tracker outage never files issues about failing to file issues.

## A browser's faults

The browser half is two pieces: the error reporter in `@jalapenolabs/anubis`, and `POST /reporting/errors`, which records what it sends as `Source::Browser` reports, filed like any other.

### In the browser

```ts
import {
  CLIENT_TIMEOUT,
  ErrorReportingBoundary,
  createAnubisApi,
  createErrorReporter,
  untimedUploads,
} from '@jalapenolabs/anubis'

export const errorReporter = createErrorReporter({
  build: import.meta.env.ANUBIS_BUILD ?? 'development',
  keptQueryParameters: [ 'tab', 'next' ],
  routes: [ '/contests/:slug' ],
  inlineScriptForbidden: import.meta.env.PROD,
})
errorReporter.install()

export const api = createAnubisApi({ hooks: errorReporter.hooks })
const appClient = ky.create({
  prefix: '/account/',
  timeout: CLIENT_TIMEOUT,
  hooks: { ...errorReporter.hooks, init: [ untimedUploads, ...errorReporter.hooks.init ] },
})
const Settings = errorReporter.lazyWithReload(() => import('./pages/Settings'))

<ErrorReportingBoundary reporter={errorReporter} fallback={<CrashScreen />}>
  <App />
</ErrorReportingBoundary>
```

An application with ky hooks of its own, such as the legal gate's `legalAcceptanceHook()` (see [legal.md](legal.md)), spreads each of the reporter's lists and adds to it, as the starter's `api/index.ts` does: a list given beside `...errorReporter.hooks` replaces the reporter's, and its `5xx` reports with it.

| Captured | By |
|---|---|
| An error nothing caught | `install()`, on `window`'s `error` event |
| A rejected promise nothing handled | `install()`, on `unhandledrejection` |
| A render that failed | `ErrorReportingBoundary`, with React's component stack |
| An API call answered with a `5xx` no application answered | `hooks`, ky's `afterResponse` on every client it is given |
| API calls that never got an answer | `hooks`, ky's `init` (when each was sent) and `beforeError` |

Each report carries the page's path and its query with every value masked but those of `keptQueryParameters` (the parameters the application navigates with, which reproduce a fault; a reset link or a consent request carries a token in the rest), the build the bundle was stamped with, and the error's message and stack, from which every URL's query is dropped, an absolute URL's or a path's. A part with no `=` is masked whole, since it can be a token passed as the whole query, and a kept value that is itself a URL keeps its path alone: `next=/claim-invitation?token=..` is filed as `next=%2Fclaim-invitation`. `tests/fixtures/reporting/masking.json` holds the cases both sides run. A page load sends each fault once and at most `maxPerPageLoad` reports (ten by default, `MAX_REPORTS_PER_PAGE_LOAD`, a third of the endpoint's hourly budget), with `fetch`'s `keepalive` so a report outlives a page that is closing. Sending never throws and never retries. Left out before anything is sent, by the rules the server applies again (below):

- Whatever is no fault of the application's: the browser talking, code injected into the page, an embedded browser's bridge, and a refusal the page forgot to catch.
- **A `5xx` carrying `x-request-id`.** The application answered it, so its server either reported the cause itself or answered on purpose (billing switched off, load shed); a browser issue would be the same fault twice, or a fault that is none. A `5xx` without one is something only the browser saw: a proxy's `502`, a gateway's `504`. Cross-origin, CORS exposes the header so the rule holds there too. This assumes the server stamps the header on every answer, error paths included, which `server::harden` does.
- A rejected ky error, known by ky's own words: an `HTTPError` (a `4xx` is the caller's refusal, and a `5xx` the request hook decided on) and a `NetworkError` or `TimeoutError` (the connection watch's to decide on). A `TimeoutError` a plain `fetch` met is filed: no hook saw it.
- Anything to the reporting routes themselves, and whatever the application's own `ignore` option says.

A failed request is filed by its route: the first of `routes` its path matches (`/contests/:slug`), or its path, whose digits and ids the server folds. Without a pattern, a slug makes each path its own fault.

### Requests that never got an answer

A request that got no answer (a dropped connection, a gateway that never answered, a cold start that outlasted the wait) is invisible to the server, which answered nothing and so filed nothing. The reporter's connection watch holds each such failure for two seconds and decides when that window closes, with everything the page went through meanwhile, because most of them are the page's life rather than a fault:

| Rule | Why |
|---|---|
| Failures in one window are one report. One alone is `browser.connection`, by its route and whether it timed out or lost its connection; two or more are one `browser.connection.lost`, fingerprinted on its kind alone, saying how many of each and listing the first eight routes | A laptop waking up fails every request it had in flight |
| A lost connection within two seconds either side of `pagehide`, `beforeunload`, the tab being hidden, or going offline or online is left out, and nothing at all is reported while `navigator.onLine` is false | Firefox reports a request a leaving page abandoned as the same network error a real failure gives, sometimes before `pagehide`, which is why the window decides and not the failure |
| A timeout is left out when its whole wait saw a lifecycle event, the tab hidden, or a heartbeat (one a second, on `performance.now()`) more than five seconds late | A hidden tab does not keep its timers, and a stopped page (a debugger, a sandbox scanning a link, a suspended machine) fires every overdue timer at once when it runs again. A lost connection is still reported in both cases |
| A read sent within two seconds of showing a tab hidden for five minutes or more is left out, however it fails | Such a tab re-requests everything at once, often before the network under it is back. The absence is measured on `Date.now()`, which a sleeping machine still advances; the request is judged by when it was sent. Writes, and anything sent later, are reported, because nothing else would |

The framework client waits `CLIENT_TIMEOUT` (25 seconds) for an answer: under the server's 30-second request timeout, so the two never give up on one request together, and past the two holds a healthy request meets (Chrome pinging an HTTP/2 connection idle for ten seconds before reusing it, and a cold start holding requests until its instance is ready), which ky's default ten seconds would report as faults that never were. `untimedUploads`, an `init` hook the framework client runs first, lets a request whose body is a file wait as long as its bytes take; an application's own clients take both.

### After a deploy

A tab still running the previous build asks for a lazy route's chunk the deploy removed, and every open tab would file it after every deploy. `errorReporter.lazyWithReload(load)` is React's `lazy` with that handled: a chunk that fails to load reloads the page once onto the deployed build and reports nothing while it does, remembering for the session which build reloaded so it cannot loop. A chunk that fails again on a build that already reloaded is reported: the deploy really lacks the file. One that fails where no reload can help (offline, or with the site's storage blocked) is shown by the error boundary and not reported.

The server drops a chunk failure whose report names a build other than the one it serves, read from beside the source maps (below), because tabs and crawlers replay older bundles: a crawler fetching a page's previous build is the common case. A report from a bundle that named no build, or to a server that knows none, is filed.

### On the server

`errors_router` serves `POST /reporting/errors`, which takes a report from any browser, signed in or not, under the `ErrorReports` budget (thirty an hour per client) and a 64 KiB body. It answers `202` whether the report was counted, filed, or left out: a browser does nothing with the difference, and a stranger probing which faults exist learns nothing from it.

**Every rule holds on the server too.** The endpoint is public and a tab still running last month's bundle sends whatever that bundle says, so before a stack is mapped or anything is counted, the server leaves out what is no fault of the application's. The browser's copy only saves the request; `anubis/tests/fixtures/reporting/verdicts.json` holds the cases both copies run.

| A report | Then |
|---|---|
| `Script error.` with no stack, or a `ResizeObserver loop` notice | Left out: the browser talking |
| At least one injected frame, and none of the application's | Left out |
| An injected frame beside one of the application's | Filed: injected code can break the application's |
| No frame, or no stack | Filed: nothing places it outside the application's code |
| A rejection that is exactly `Object Not Found Matching Id:<n>, MethodName:<name>, ParamCount:<n>`, named `Error` or nothing, with no stack | Left out: CefSharp, the Chromium .NET desktop applications embed (and email security scanners open links in), rejecting a call to an object its host tore down. Anything else carrying those words is filed |
| A rejection that is ky's `HTTPError`, `NetworkError`, or `TimeoutError`, by ky's own words | Left out |
| A chunk that failed to load, naming a build other than the deployed one | Left out |

A frame is injected when its scheme is any browser extension's (`[a-z][a-z0-9+.-]*-extension://`, which covers `ms-browser-extension://` with the rest), read from the stack and the component stack alike. Where the deployment declares `IntakeBuilder::inline_script_forbidden` (and the browser `inlineScriptForbidden`), a frame located at **the page's own path** is injected too: under a content security policy that runs script from files alone (no `'unsafe-inline'`, nonce, or hash), code there is something else's, a cookie-banner autoclicker or an automation tool. It is matched by the page's path alone, so a report from a page the visitor reached after the injection is still filed, which is the safe direction. Declare it only where the framework's own policy governs the page, as the starter does when its server serves the single-page application; it is off by default.

| Kind | Fingerprinted on |
|---|---|
| `browser.error`, `browser.rejection`, `browser.render` | The message and the first three frames of the stack, **after** the stack is mapped back to source and written one way whichever browser sent it |
| `browser.request` | The method and the route the application named, or the path, normalized, so a route over many ids is one fault and the `5xx` statuses one family |
| `browser.connection` | The method, the route or path, and whether it timed out or lost its connection |
| `browser.connection.lost` | Its kind alone |

**What an issue says about a browser's report.** A report must be enough to act on without asking anybody:

| Fact | From |
|---|---|
| Page | The page's path and its query, every value masked but `kept_query_parameters`' |
| Route, Query | A failed request's route pattern and masked query |
| Build | The bundle's build |
| Server build | `IntakeBuilder::server_build`, the build the server runs, beside which a stale tab's bundle stands out |
| Browser | The request's `User-Agent`, the one thing here the page did not write |
| Account | The signed-in account's id, the label every report naming an account uses. Never an address |
| Request id | The report's own request, which finds its log lines |
| Received, Instance started | When the report arrived, and when the receiving instance came up: a lost connection received seconds after its instance started is about a cold start, which nothing else records |

The server masks the page's and a request's query with its own list (`IntakeBuilder::kept_query_parameters`), which is the one that counts: a stale or foreign bundle cannot skip it. A message, a stack, and every signature stay query-free. These are a browser report's own facts; a server's `Build` and `Revision` reach a report through `Reporter::with_fact`, which a browser's report, recorded straight through `record`, does not pass, so `Server build` is how it names the server's.

**A fault nobody has seen is bounded twice.** Every new fingerprint is a row and may become an issue, and the hourly ceiling of ten issues is shared with the server's own faults, so a stranger inventing stacks must not be able to take it. A known fault is always counted. A new one is recorded only while every browser together has introduced fewer than `new_browser_faults_per_hour` this hour (`DEFAULT_NEW_BROWSER_FAULTS`, five, read with `new_since`) and then only while its client has introduced fewer than `new_faults_per_client_per_hour` (`DEFAULT_NEW_FAULTS_PER_CLIENT`, three, charged to `Budget::NewErrorReports`), so a report the window turns away never spends its client's share. Both are decided, and the report recorded, under an advisory lock, so reports arriving together cannot all pass one count. By default the window is half the ceiling and the server keeps the other half; an application raising it to the ceiling or past gives that up, which the intake warns about at boot, and a client's share above the window is refused at boot. A genuine breakage with more distinct faults than the window is heard in the next hour. The window is one pool for every browser, which is its cost: anybody who fills it with invented faults each hour keeps a real breakage that hour from being filed (its occurrences are still answered `202`, and logged as dropped). An application that would rather hear every signed-in account's faults raises the window, and pays for it in issue slots.

### Readable stacks without publishing source maps

A minified frame names `index-1a2b3c.js`, line 1, column 48213, and a function called `Xe`: nothing anyone can read, and a new fingerprint with every build. So the build keeps its maps and the server reads them:

1. `anubisBuild({ build })` from `@jalapenolabs/anubis/vite` names the build after the release and when it was built (`0.1.0+lx3k9a2b`), so two deploys of one release are two builds however rarely the version is bumped, and defines it as `import.meta.env.ANUBIS_BUILD` for the reporter, sets `build.sourcemap` to `'hidden'` (the bundle names no map, so a browser never asks for one), then moves every `.map` the build wrote out of `dist/` into `sourcemaps/` beside it, keeping its relative path, and writes the build's name there as `build.txt`. Nothing serves that directory, so the application's source is never published with its bundle. Once every plugin has written, it searches `dist/` again and **fails the build** if a map is there, so a later step adding one back is caught at build time.
2. The server is told where they are with `SOURCE_MAPS_DIR`, and `SourceMaps::open` indexes them once at boot by the name of the script each describes, and reads `build.txt` as the deployed build. A frame is looked up by its script's **file name**, in that index only, so nothing a browser sends becomes a path on the server, and an extension's frame is never looked up.
3. Each frame the maps know is rewritten as `at src/pages/Settings.tsx:42:7` before the report is fingerprinted. A mapped frame names no function: the name a map holds at a position is the identifier written there (`Error`, for a `throw new Error(..)`), not the function the frame is in. Only a source's path, line, and column leave a map; its `sourcesContent` stays on the server.

A frame the maps cannot place (a browser still running the previous deploy's bundle, a deployment without `SOURCE_MAPS_DIR`) is filed as the browser sent it, its function name left out of the fingerprint because a minified name changes with every build, and so is a bundle's build hash wherever a signature still names one (`index-Dosbp4Bq.js`, base64 rather than the hex normalizing masks), a lazy chunk that failed to load included.

Parsing a map is the one costly thing here, and the stack is a stranger's, so every bound is on what one report may ask for, past which its frames are filed as sent: at most three scripts (`MAX_SCRIPTS_PER_REPORT`) and thirty frames (`MAX_FRAMES_PER_REPORT`), its stack and component stack together. Maps are parsed **one at a time for the whole process**, on the blocking pool password hashing shares, so concurrent reports can never park it; a report waits at most two seconds (`PARSE_WAIT`) for its turn. At most 32 parsed maps are kept (`MAX_PARSED_MAPS`), the least recently used let go first, and a parser that panics leaves its script's frames as sent.

In development Vite serves unbundled modules, so the stacks are already readable and nothing is mapped.

## Feedback and bug reports

`user_reports_router` serves `POST /reporting/user-reports`, which takes what a person writes: `{ "kind": "feedback" | "bug", "message", "page", "build", "email", "turnstile_token" }`, the page's query masked as a fault report's is, at most 5,000 characters of message (`USER_REPORT_LIMIT`), under the `UserReports` budget (ten an hour per client). It answers `202` with the report's id. In `@jalapenolabs/anubis` it is `api.sendUserReport(..)`; the starter's account menu opens a form for it.

| Who sends it | Then |
|---|---|
| A signed-in account | The report is the account's, and a reply goes to the account's own address. No Turnstile |
| Someone not signed in | The report must carry a Cloudflare Turnstile token, verified with the `TURNSTILE_SECRET_KEY` the credentials store holds before anything is stored. `email`, when given, is where a reply goes |

Every refusal carries a code a form branches on: `turnstile_required` (`400`, no token), `turnstile_failed` (`400`, Cloudflare refused the token), `turnstile_unavailable` (`503`, Cloudflare could not be asked or refused the secret itself), and `turnstile_unconfigured` (`503`, no secret is stored, so only accounts may report). **Turnstile fails closed**: whatever stops a token being verified refuses the report, and a signed-in report never depends on it. An account still on an operator's temporary password reports as someone not signed in, so the form stays the way such a person says they are stuck.

| Where | What it holds |
|---|---|
| `user_reports` | What they wrote, as they wrote it; the page, the build, and the browser; the account, or the address someone not signed in left |
| The issue | What they wrote, redacted, in a block that cannot be closed early; the page, the build, the browser; the account's id. **Never an address** |
| The staff channels | `user_report.submitted`, with the message, the page, the build, and the account's id, redacted as every message is. `IntakeBuilder::announce_user_reports_without_message` (or `NewUserReport::announced_without_message`) leaves the message out, for channels that go to a third party that keeps what it is sent, or are read by agents; the issue still quotes it |

`submit_user_report` stores a report, queues its `FileUserReport`, and emits `user_report.submitted`, in one transaction, and is a library call too: an application with a form of its own calls it after its own checks. Each report becomes an issue of its own, labelled `bug` or `feedback`; nothing is deduplicated, because two people writing about one problem have told the team two things. Filing runs on its own `user_reports` queue, so a worker wired before user reports existed leaves them waiting rather than dead-lettering them, and follows a fault's rules, with `filed` for `open`: nothing configured is `unconfigured` (the report is kept, and was announced, but is not filed later: a person's report has no next occurrence to file it, so an operator reads what arrived before the tracker was configured with `recent_user_reports`), a refusal is `failed` with the tracker's words, and an outage fails the job, which tries twenty times, about seven hours, because no later occurrence will file the report again. A job that runs out sits in `dead_jobs` with its row still `queued`. The job marks the row `create_unconfirmed` before it asks, and a later attempt searches for an open issue carrying the report's id before creating, as a fault's filing searches for its fingerprint. `recent_user_reports` reads the latest for an operator's screen.

### Turnstile

| Credential | Kind | What |
|---|---|---|
| `TURNSTILE_SITE_KEY` | Public setting | The widget's site key, served to browsers at `/platform/public-settings` |
| `TURNSTILE_SECRET_KEY` | Secret | What a token is verified with. Its check asks Cloudflare with a token that can never pass: a good secret is refused for the token, a bad one for itself |

A secret Cloudflare refuses in use is recorded against the credential, which warns operators the first time, exactly as a refused GitHub token is. Cloudflare's [test keys](https://developers.cloudflare.com/turnstile/troubleshooting/testing/) (`1x0000000000000000000000000000000AA` always passes) stand in during development.

A page rendering the widget loads Cloudflare's script and frame, which the content security policy refuses until the deployment names them: `CSP_ALLOWED_SOURCES="script-src https://challenges.cloudflare.com; frame-src https://challenges.cloudflare.com"` (see [server.md](server.md#extending-it)). The starter's form is for signed-in accounts and renders no widget.

## What a report says about its request

A report has to be enough to act on without asking anybody, so a fault in a request names who and where. The request span `server::harden` opens is the one record of a request that lasts as long as it does, and the reports read it (see [server.md](server.md#request-logging) for its fields):

| Fact | From |
|---|---|
| Method | `http.request.method` |
| Route | `http.route`, the route the router matched; absent when none did |
| Path | `url.path` |
| Query | `url.query`, decoded and masked (see [Redaction](#redaction)) |
| Request id | `request.id`, which finds the request's log lines |
| Account | `enduser.id`, the account's id, recorded when a session (`CurrentUser`, `SignedIn`) or a connected client's token (`oauth_server::Bearer`) resolves it, or by an application route that resolves an account its own way, under `server::ENDUSER_ID_FIELD`. Never an address |

| Net | Carries |
|---|---|
| `ERROR` event | All of them, read from the event's own span scope, before the event's fields: an event can carry any number of fields, and when a report is full it is those that give way |
| Unexplained `500` | The method, route, path, query and request id from the request itself, and the account and the source from the request span, because the handler learns both after the middleware handed the request on |
| Panic | None: the hook is process-wide and knows its thread, its location and its backtrace, not its request |

Three things take the request's facts away. A router not passed through `harden` has no request span. A filter that turns `INFO` off for `anubis::server` turns the span off with it. And the unexplained-`500` net reads the span through the subscriber's span registry, which `telemetry::init_with_reporting` builds and `ErrorLayer` fills, so an application composing a subscriber of its own keeps both or loses the account on that net.

None of these facts is part of a fingerprint, so carrying more of them moved no fault: a test pins fingerprints taken before they were added.

## Facts on every report

`Reporter::with_fact(label, value)` adds a fact to every report filed through the reporter, for what is true of the whole process rather than of one fault: the build it runs, the revision it was deployed as. A report the framework builds itself (an `ERROR` line, a panic, an unexplained `500`) has no other way to carry them.

- **Held by the reporter, not the handle.** Every clone carries them, the ones already handed to `ErrorLayer` and the panic hook included, so capture is installed first and the build stamped once it is read.
- **One per label.** A second fact under a label replaces the first, and a report that states a fact under the same label itself keeps its own: a browser's report naming its bundle's `Build` is not overwritten by the server's.
- **Always kept.** They come last and a full report's own last facts give way to them. At most `MAX_REPORTER_FACTS` (five) per reporter, so a report keeps fifteen rows of its own; past that a new label is dropped with a warning.
- **Masked** like every other value.
- **Only through a reporter.** A report recorded straight through `record`, as a browser's usually is, carries only the facts it was built with.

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

An issue quotes the latest occurrence, not the first, and says when it happened, to the minute in UTC, as the hourly comment says when the latest one did. Both read the row's `last_seen_at`, which the upsert that stores the quoted occurrence moves with it.

Counting is an upsert under the row's lock, so a burst of a new fault files once. A filing marks the row `create_unconfirmed` before the request goes out, and a later attempt that sees it searches the tracker for an open issue carrying the fingerprint in its body before creating, adopting what it finds.

## In the staff channels

A filing that opens an issue (a new fault, or one back after its issue was closed) posts `error_report.filed` to the [staff channels](staff-channels.md) that subscribe to it, linking to the issue, and the hourly recheck that tells an open issue how often its fault happened since posts `error_report.recurring` with the count. Each is written in the transaction that records the filing or the count, so a filing recorded is a filing announced, once. Both follow the tracker: a deployment with no tracker configured counts faults and posts nothing about them.

## Redaction

Every text a report holds passes through `reporting::redact` as it is built, and so does every place the framework writes text it did not author: a reporter's facts, the request span's query, every staff channel message and payload, a credential check's words, and a tracker's refusal. Issue bodies render every value as a code span or a fenced block that cannot be escaped, so nothing a failure said renders as markdown or mentions anybody.

### One function over a registry

`redact` reads one registry of secret patterns, configured at two levels:

- **The framework's**, always present: every shape of secret the framework holds, mints, or is handed (below).
- **The application's**, registered at boot with `register_secret_patterns`, beside `Reporter::new`: a mail provider's `xkeysib-` keys, an issue tracker's `ATATT` tokens, a chat webhook's address, an LLM vendor's key prefix. An application never forks the framework to protect a secret it holds.

| `SecretPattern` | Recognizes | Becomes |
|---|---|---|
| `prefixed(prefix)` | A token starting with a fixed prefix and running on for at least eight token characters, a URL's path included | `[redacted secret]` |
| `field(name)` | A value shaped like a secret (eight characters or more, not all lowercase letters) under a name in text, and any value under it in a query or a staff channel payload's key, case ignored | `name: [redacted]` |
| `regex(pattern)` | Any other shape, in the `regex` crate's syntax | `[redacted secret]` |

Each constructor answers `InvalidSecretPattern` for a pattern that would mask ordinary text or nothing at all, so a bad one fails at boot: a prefix under four characters, holding whitespace, or with no letter or digit (`----`); a field name under four characters (`id`, `key`), outside letters, digits, `_`, `-` and `.`, or not starting and ending with a letter or a digit; and a pattern that does not compile or can match an empty span anywhere (`a*`, `\b`, `x*\b`), which is read off the pattern's syntax rather than tried against a sample. `register_secret_patterns` answers one too when the patterns compile alone but not together, past the `regex` crate's size limit, and leaves the process's rules as they were. It compiles the new rules before it swaps them in, so nothing masking text waits on it. A prefix starting with a letter must also start a word (`ATATT` never matches inside `CATATTACK`), and a key's body may hold a full stop but never end on one, so a sentence ending in a key keeps its full stop.

**The registry is the process's.** The text it protects is masked by code that holds no handle to pass it through (a panic hook, a tracing layer, the request span, a staff channel delivery), so one registration at boot reaches every one of them. It only grows: registering again adds patterns, and nothing is ever taken away. `Redaction` is the same rules as a value (`Redaction::framework().with([...])?`), for an application to test its patterns without registering them in the process.

### What the framework masks

| Shape | Example | Becomes |
|---|---|---|
| A PEM private key, a DKIM key among them | `-----BEGIN PRIVATE KEY-----...` | `[redacted private key]` |
| A credential header | `Authorization: Bearer abc`, `Cookie: ...` | `Authorization: [redacted]` |
| Credentials in a URL, `SMTP_URL`'s and a password-only Redis URL's among them | `postgres://app:hunter2@db/x` | `postgres://app:[redacted]@db/x` |
| A secret-named field (below) | `password=hunter2`, `"token": "abc"` | `password=[redacted]` |
| A bearer or basic credential | `Bearer abc.def` | `Bearer [redacted]` |
| An SMTP `AUTH` exchange, its mechanism in capitals and its credential not all lowercase | `AUTH PLAIN AGFkYQ...` | `AUTH PLAIN [redacted]` |
| A vendor key | `ghp_`, `github_pat_`, `sk-ant-`, `sk-`, `AIza`, `xox`, `AKIA` | `[redacted secret]` |
| A Stripe key or webhook secret, and the signing secret the framework mints for a webhook endpoint | `sk_live_`, `sk_test_`, `rk_live_`, `rk_test_`, `whsec_` | `[redacted secret]` |
| A Cloudflare Turnstile key (a site key too, which is public) | `0x4AAAAAAA...` | `[redacted secret]` |
| A Slack or Discord webhook address with its path, whose path is its credential (a Discord address naming its API version too) | `https://hooks.slack.com/services/T0/B0/x`, `https://discord.com/api/v10/webhooks/1/x` | `https://hooks.slack.com/[redacted]` |
| A JSON web token | `eyJ...eyJ...sig` | `[redacted secret]` |
| An email address, always | `ada@example.com` | `[redacted email]` |

A secret-named field is one called `password`, `passwd`, `pwd`, `secret`, `client_secret`, `token`, `access_token`, `refresh_token`, `id_token`, `api_key`, `session`, `session_id`, or `csrf`, whose value is masked whatever it is, or one of the framework's secrets that travel under a name of their own, whose value is masked when it is shaped like a secret (eight characters or more, not all lowercase letters, so `the user_code: was missing` stays a sentence): the session cookie (`anubis_session`), the MFA challenge's `mfa_token`, a device's `device_code` and `user_code`, a PKCE `code_verifier`, an `upload_token` or `download_token`, a signed URL's `X-Goog-Signature`, `X-Goog-Credential`, `X-Amz-Signature` and `X-Amz-Credential`, and the credentials by name (`ANUBIS_SECRET_KEY`, `STRIPE_SECRET_KEY`, `STRIPE_WEBHOOK_SECRET`, `TURNSTILE_SECRET_KEY`, `REPORTING_GITHUB_TOKEN`, `DKIM_PRIVATE_KEY`, `SMTP_URL`). The framework's own tokens (a session, an OAuth access or refresh token, a reset link's) are random base64url with no shape of their own, so they are masked by the name or the header they travel under, never by their length: a rule masking every 43-character word would mask hashes and ids too, and move the faults that quote them.

### After decoding

A secret quoted inside a URL or a JSON string is often escaped: `%2B` inside a token, `\u002d` in JSON, `\/` for every slash of a webhook's address, `\"` around every key of JSON quoted inside JSON. So the text is masked as written, and then once more as a decoded copy: every escape in it (`%XX`, `\uXXXX`, `\xXX`, `\/`, `\"`) decoded, escapes nested inside escapes included (up to three rounds, for `%252D`), and consecutive percent escapes read together as UTF-8. **The decoded reading may add masks and never removes one**, and it adds one only where an escape hid it:

| Rule | Why |
|---|---|
| A mask the decoded copy finds is laid over the bytes of the text as written it was decoded from | `Bearer abcdefgh%2Bijklmnop` reads `Bearer [redacted]`, one secret rather than a masked head and a visible tail; `GET /users/ada%40example.com` reads `GET /users/[redacted email]` |
| It is added only when an escape lies inside its match or right against it | Against it is where an escape decides whether a word starts or ends: `key%3Dsk-ant-...` has no word boundary before the key as written, and has one decoded. A match with no escape in or against it reads the same as written, which the reading as written already decided |
| Beside a mask the text as written already has, the escape has to lie in what the new mask adds | Decoded, `postgres://app:hunt%2Fer2@db.internal` holds a slash the URL rule stops at, and the address rule would read `er2@db.internal`: the password stays masked as written and the host stays readable |
| Every mask the text as written has stays | A `%22` inside `password=hunter%22two` never cuts it short |

**Nothing decoded is ever written out.** The masks are written over the text as written, and every escape outside them stays as it was: JSON quoted inside JSON keeps its backslashes, `"{\"password\":\"[redacted]\"}"`. So text holding no secret is never changed by redaction, and a control character an escape spells (`%00`, `\u0000`) never reaches a report or a `JSONB` column.

The decoded copy reads its separator as literal text does, so an escaped colon after a general name is a field: `the token%3A value` reads `the token%3A [redacted]`, exactly as `the token: value` does.

**Masking costs time in proportion to the text, however many masks it holds.** Each rule's matches are merged into the masks so far in one ordered pass, and a match is placed back in the text by a binary search, so a text of a hundred thousand addresses costs what reading it costs. A test masks a request head's worth of them, as written and escaped, against a bound that tells linear from quadratic.

### Fingerprints do not move

A report's signature is redacted before it is hashed, so a rule that masked something ordinary would move every fault it appears in, and each would be filed again. So text holding no secret is never changed by redaction, escapes included, and a test pins the fingerprints of signatures that could be mistaken for one: escapes that decode to nothing secret, a percent sign, backslashes, OAuth error words such as `expired_token:`, names ending in a secret's name, and secrets masked by the shapes above. A fault whose signature quotes a secret a pattern newly recognizes moves, and is filed once more, masked, which is the point; an application registering a pattern moves the faults that quoted that secret the same way.

### A request's query

A request's query is decoded before it is masked, because a query spells an address's `@` as `%40`, and then read as the pairs it is. A credential's value is masked whole, since decoding turns `+` into a space and a text rule stops at one. A parameter carries a credential when its name, or any part of it split on `_`, `-` and `.`, is a secret's name (`reset_token`, which the text rule's word boundary misses), an application's field, or is `code` (an OAuth callback's code, a device's `user_code`). The query pass can be stricter than the text rules because a query is never hashed: masking `code` in the text rules would move the fingerprint of every fault whose message names one. An OAuth `state` is kept, being a nonce spent by the time anything fails; a `country_code` reads `[redacted]`, which is the price of the rule. **Only a query's first 2 KiB is read** (`QUERY_LIMIT`), cut after the last whole pair inside it so no value is split, and the rest is written as `[cut]`: every request's span records the query before anybody is authenticated, and a request line can carry hundreds of kilobytes of it.

### What it cannot do

It recognizes shapes and names, so a secret with neither (a password printed bare in the middle of a sentence) passes through. The first line of defence is still never putting a secret into an error message; this is the second.

## GitHub

A fine-grained personal access token scoped to one repository with **Issues: read and write** is all `GitHub` needs. Every request pins API version `2022-11-28`. A `401`, a `404`, a `410`, and a `403` without a spent rate limit are refusals, in words an operator can act on; a `5xx`, a `429`, and a rate-limited `403` are outages the queue retries. Only a refusal of the token itself (the `401` and the `403`) is recorded against it through `Credentials::record`, with every write GitHub accepts, naming the token used so a token replaced in between is neither blamed nor credited. `GitHub::with_api_root` points it at GitHub Enterprise or at a test's fake.

## The rate limit budgets

| Budget | Per client | On |
|---|---|---|
| `ErrorReports` | 30 an hour | `POST /reporting/errors` |
| `NewErrorReports` | 3 an hour, or the intake's `new_faults_per_client_per_hour` | A browser fault nobody has seen, charged by the handler alone |
| `UserReports` | 10 an hour | `POST /reporting/user-reports` |

An application serving an endpoint of its own for browser reports bounds new fingerprints the same way, with `reporting::seen` and `reporting::new_since`.

## Migrations

`error_reports` and `user_reports` are framework tables, applied by `run_pending_migrations`. The framework's migrations and an application's share one version table, so a framework migration's version must never equal any application migration's version.
