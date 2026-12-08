# Error reporting

`anubis::reporting` turns an application's own failures into issues in a tracker, **one issue per fault** however often the fault recurs. A `500`, a panic, an `ERROR` log line, a browser that crashed rendering a page, and a background task that fell over all become a `Report`; every report is counted against a fingerprint in the `error_reports` table; and a fingerprint is filed once, by a durable job, through a `Tracker` the application configures. GitHub issues is the tracker the framework ships.

Nothing here can make a failure worse. Reporting a fault never blocks, never fails the request that hit it, and never calls the tracker on a request path.

## The pieces

| Piece | What it does |
|---|---|
| `Report` | One occurrence: a source, a kind, a one-line summary, a signature, an optional subject, facts, and a detail. **Redacted and clipped as it is built**, so no unmasked text can reach the database or the tracker. |
| `record(connection, &report)` | Counts the occurrence and, in the same transaction, queues the filing job when one is due. |
| `Reporter` / `Inbox` | A cheap, non-blocking handle for code that cannot await (a panic hook, a tracing layer), and the task that drains it into `record`. `Reporter::with_fact` adds a fact to every report it files. |
| `Filer` | Runs `FileErrorReport` jobs against a `Tracker`. |
| `Tracker` | The seam: where issues go. Four calls: create, find an open issue carrying a fingerprint, ask whether one is open, comment. |
| `github::GitHub` | The GitHub implementation, over the REST API, asking a `Credentials` for its token on every call. |
| `ErrorLayer`, `install_panic_hook`, `instrument` | Capture: every `ERROR` event, every panic, and every `500` that logged no cause. |
| `report_as` | Files the faults of a router's requests under another source, as the MCP endpoints are. |

## Wiring an application

```rust
use anubis::reporting::{self, Filer, FileErrorReport, Reporter, Source};

// First thing in main: reports wait in the reporter until the pool exists.
let (reporter, inbox) = Reporter::new(Source::Server);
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

// On the job worker of the one process that files.
let filer = Filer::new(pool.clone(), Arc::new(reporting::github::GitHub::new(credentials)), "My product");
worker.register(move |job: FileErrorReport| {
    let filer = filer.clone();
    async move { filer.file(job).await }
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

The layer ignores the `anubis::reporting` target and the job worker's lines about `FileErrorReport`, so a tracker outage never files issues about failing to file issues.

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

Every text a report holds passes through `reporting::redact` as it is built: credential headers, bearer and basic credentials, secret-named fields in a query or JSON, credentials in a URL, vendor key shapes (`ghp_`, `github_pat_`, `sk-ant-`, `sk-`, `AIza`, `xox`, `AKIA`), JSON web tokens, PEM private keys, and every email address. Issue bodies render every value as a code span or a fenced block that cannot be escaped, so nothing a failure said renders as markdown or mentions anybody.

A request's query is decoded before it is masked, because a query spells an address's `@` as `%40`, and then read as the pairs it is. A credential's value is masked whole, since decoding turns `+` into a space and a text rule stops at one. A parameter carries a credential when its name, or any part of it split on `_`, `-` and `.`, is a secret's name (`reset_token`, which the text rule's word boundary misses), or is `code` (an OAuth callback's code, a device's `user_code`). The query pass can be stricter than the text rules because a query is never hashed: masking `code` in the text rules would move the fingerprint of every fault whose message names one. An OAuth `state` is kept, being a nonce spent by the time anything fails; a `country_code` reads `[redacted]`, which is the price of the rule.

## GitHub

A fine-grained personal access token scoped to one repository with **Issues: read and write** is all `GitHub` needs. Every request pins API version `2022-11-28`. A `401`, a `404`, a `410`, and a `403` without a spent rate limit are refusals, in words an operator can act on; a `5xx`, a `429`, and a rate-limited `403` are outages the queue retries. Only a refusal of the token itself (the `401` and the `403`) is recorded against it through `Credentials::record`, with every write GitHub accepts, naming the token used so a token replaced in between is neither blamed nor credited. `GitHub::with_api_root` points it at GitHub Enterprise or at a test's fake.

## The rate limit budget

`rate_limit::Budget::ErrorReports`, thirty an hour per client, is for an endpoint a browser reports through without a session. Bounding how many new fingerprints a stranger may introduce is the application's decision; `reporting::seen` and `reporting::new_since` are what it is decided with.

## Migrations

`error_reports` is a framework table, applied by `run_pending_migrations`. The framework's migrations and an application's share one version table, so a framework migration's version must never equal any application migration's version.
