# Credentials

A deployment's secrets and settings live in the database, sealed, rather than in its environment. An operator replaces one from a settings screen and every process, the API and every worker, uses the new value at once: no `.env` edit, no restart. Each credential can carry an expiry and a check against its provider, and operators are warned before it lapses and the first time a provider refuses it. `anubis::credentials` is the whole feature.

## What stays in the environment

Only what a process needs before it can reach the database, and its process settings:

| Variable | Why it cannot move |
|---|---|
| `DATABASE_URL` | The store lives behind it |
| `REDIS_URL` | Realtime and sessions connect before anything is read |
| `ANUBIS_SECRET_KEY` | Every stored secret is sealed with it, so it cannot be stored beside them |
| `ANUBIS_PREVIOUS_SECRET_KEY` | Set only for the length of a key rotation; see [below](#rotating-anubis_secret_key) |
| Process settings | `PORT`, `APP_URL`, `SPA_DIR`, `STRIPE_API_BASE`, the rate limit and avatar knobs, and the rest of `anubis::config` |

Everything else (Stripe's keys, the SMTP relay and its sender, the DKIM key, each sign-in provider's client, the GitHub token error reports are filed with, the Cloudflare Turnstile keys a stranger's report is verified with, and whatever the application declares) is a credential.

## A credential

One row of the `credentials` table per name, and a name is spelled like an environment variable: `STRIPE_SECRET_KEY`, `OVH_APPLICATION_SECRET`. The framework's own credentials are exactly the variables they replace, which is what lets an environment seed the store; see [From the environment, once](#from-the-environment-once).

A `Definition` declares each one, in one of three kinds:

| Kind | Stored | Read back |
|---|---|---|
| `Kind::Secret` | Sealed with `anubis::auth::secret_box` under `ANUBIS_SECRET_KEY` | Never. A secret is replaced, not read: no route, screen, log line, audit row, or event carries it |
| `Kind::Setting` | As written | By operators, on the settings screen. A sender address, an OAuth client id |
| `Kind::PublicSetting` | As written | By anyone: `GET /platform/public-settings` serves it to browsers. An analytics id, the Turnstile site key. Never a secret |

The kind is the declaration's, read every time, never a column: a setting is served to browsers only while its declaration says public, a value is shown to operators only while its declaration says setting, and a name an application declares a secret after it was stored in the clear is sealed by the next boot. A stored flag could outlive the declaration that set it and serve what has since become a secret.

Beside the value a row keeps an optional expiry (typed in by an operator, or stated by the provider, which wins), when it was last checked and last accepted, when the provider first refused it and its words then, and when and by whom the value was last set.

Clearing a credential keeps its row, holding no value. That is what stops a variable left in the environment from bringing a deleted secret back on the next boot.

### The framework's credentials

| Name | Kind | Shown under | Check |
|---|---|---|---|
| `STRIPE_SECRET_KEY` | Secret | Stripe | Reads the account's balance |
| `STRIPE_WEBHOOK_SECRET` | Secret | Stripe | |
| `SMTP_URL` | Secret | Email | Signs in to the relay and sends nothing |
| `MAIL_FROM` | Setting | Email | |
| `DKIM_PRIVATE_KEY` | Secret | Email | |
| `DKIM_SELECTOR`, `DKIM_DOMAIN` | Setting | Email | |
| `<PROVIDER>_OAUTH_CLIENT_ID`, `<PROVIDER>_OAUTH_ISSUER` | Setting | `<Provider>` sign-in | |
| `<PROVIDER>_OAUTH_CLIENT_SECRET` | Secret | `<Provider>` sign-in | |
| `REPORTING_GITHUB_REPOSITORY` | Setting | Error reports | |
| `REPORTING_GITHUB_TOKEN` | Secret | Error reports | Reads the repository; GitHub's answer states the token's expiry |
| `TURNSTILE_SITE_KEY` | Public setting | Turnstile | |
| `TURNSTILE_SECRET_KEY` | Secret | Turnstile | Asks Cloudflare's `siteverify` with a token that can never pass: a good secret is refused for the token, a bad one for itself |

Each value is held to the rules the environment is held to at boot: a Stripe key starts with `sk_` or `rk_`, a relay URL is `smtp://` or `smtps://`, a DKIM key parses, an issuer is an http(s) URL, a repository is `owner/name`. A value that fails is refused before anything is stored, in a sentence that never quotes it.

Groups are put together the same way too. A relay with no sender, or a webhook secret with no key, reads as not configured, and the sentence saying so is listed in `Credentials::problems` and heads the settings screen. Values are stored one at a time, so a group is allowed to be incomplete for as long as an operator is still filling it in, and only the part that does not fit is switched off: a DKIM key with no selector sends mail unsigned rather than not at all, and a half-configured sign-in provider leaves the others enabled.

### Declaring an application's own

```rust
use anubis::credentials::{Catalog, Credentials, Definition};

let credentials = Credentials::builder(pool.clone(), &config, &roles)
    .catalog(
        Catalog::framework()
            .define(Definition::secret("OVH_APPLICATION_SECRET", "OVH", "Application secret").check(OvhCheck))
            .define(Definition::public_setting("ANALYTICS_ID", "Analytics", "Measurement ID")),
    )
    .start()
    .await?;
```

`Definition::validate` adds a validator for what an operator types. `Catalog::with_check` replaces how a framework credential is checked, for GitHub Enterprise or a test's fake.

## Reading

`Credentials` is a cheap handle every process holds, and every read comes from memory, so a read never waits on the database:

- `credentials.get("OVH_APPLICATION_SECRET")` answers a `Secret`, whose `Debug` prints `Secret(...)` and whose memory is cleared on drop; `expose()` hands over the value for the call that needs it.
- `credentials.stripe()`, `credentials.smtp()`, and `credentials.oauth_providers()` answer the framework's groups, already put together.
- `credentials.public_settings()` answers every public setting by name.

The framework's consumers read at every call rather than once at boot, which is what makes a replaced value take effect:

| Consumer | Built with |
|---|---|
| Email | `Mailer::from_credentials(&credentials)`: the relay at every send, the log while none is stored. The transport is rebuilt only when the relay, sender, or DKIM key changed, so its connection pool lives as long as its relay |
| Billing | `billing::router`, `billing::webhook_router`, `Reconciler::new`, `Subscriptions::new`, and `Wallets::new` take `&credentials`. Billing switches itself on the moment a key is stored |
| Sign-in providers | `auth::router_with(.., Options::new().credentials(&credentials))`: a provider is enabled the moment its client id and secret are both stored |
| Error reports | `reporting::github::GitHub::new(Arc::new(credentials.clone()))`: `Credentials` is a `github::Credentials`, and records how GitHub answered against the token |
| User reports | `reporting::Intake::builder(pool, &credentials, &rate_limit)`: a stranger's report is verified with `TURNSTILE_SECRET_KEY` as it stands, and a secret Cloudflare refuses is recorded against it. See [reporting.md](reporting.md#turnstile) |

`Credentials::from_config(&config)` is the environment's values read once, for tests and for an application that keeps its secrets in the environment. It reads exactly as the store does and refuses every write. Either way, in production the credentials warn when they are built (or, for the store, loaded) if billing is off for want of Stripe's keys, and each mailer warns as it is built if it is falling back to the log.

## Every process keeps current

A trigger on the table notifies Postgres's `anubis_credentials` channel whenever a value changes, and every process holds one connection of its own listening on it and reloads when it hears it. Postgres rather than Redis, for two reasons: Postgres is the one store every deployment has, and a notification is delivered only when the transaction that wrote the value commits, so no process can ever read a value that was rolled back. A trigger rather than a call in the writing code, so that a value written by anything (the settings screen, `anubis secret rotate`, an operator at a `psql` prompt) reaches every process.

The listener listens first and loads second, so a change committed in between is either in the load or notified after it. A process that loses its listening connection reconnects with a widening wait (one second, doubling, at most thirty), listens, and reloads everything, so nothing written while it was away is missed; and it asks the connection to answer once a minute, because a connection a network device dropped silently looks exactly like a quiet one. The keepalive and every reload must answer within ten seconds, or the connection is given up and the listener reconnects. Reloads never wait on one another: each read is numbered as it starts, and a read that finishes after a newer one is dropped. `Builder::start` opens the listening connection itself, so a process that cannot keep current fails at boot rather than serving stale values.

`LISTEN` belongs to a session, so `DATABASE_URL` must reach Postgres directly or through a pooler in session mode. A transaction-mode pooler delivers no notifications.

The process that wrote a value reads it at once after `Credentials::refresh`, which the operator routes call before answering; every other process reads it within moments.

## Writing

```rust
credentials.set(&mut connection, &context, "OVH_APPLICATION_SECRET", &value, Some(expires_at)).await?;
credentials.set_expiry(&mut connection, &context, "OVH_APPLICATION_SECRET", None).await?;
credentials.clear(&mut connection, &context, "OVH_APPLICATION_SECRET").await?;
```

Each runs in a transaction on the caller's connection, or a savepoint of the caller's own, so a write joins the change it belongs to. A new value forgets everything known about the one it replaced: when it was checked, what the provider said, the warnings it earned, and its expiry unless a new one is given.

A name nobody declared is accepted too, and stored as a secret. That is for a feature keeping values of its own, such as one [staff channel's](staff-channels.md) webhook address: the feature declares nothing, owns the name, and manages it through its own screens. The operator routes reach declared names only. Such a name is sealed, audited, and recorded against like any other, and the feature that owns it is the one to tell people about it: the store never relays it, never warns operators about it, and never names it in a notice, because the operators' screen does not list it and a notice naming `STAFF_CHANNEL_...` would lead nowhere.

Every write is recorded in the audit log as `credential.set`, `credential.replaced`, `credential.expiry_changed`, or `credential.cleared` against the subject `Platform::Credential`, labelled with the name, at the platform tier (neither a team nor an organization). The only field a change set ever names is `expires_at`.

## From the environment, once

`Builder::start` seeds every declared credential the store has never held from the variable of the same name, recorded as `credential.set` by the system. An application upgrading onto the store therefore keeps working with the `.env` it has, and the variables can be deleted from it at leisure. Once a name is in the store, the environment is never read for it again, whatever the variable says on later boots, and is not held to anything either. A seed that fails its definition's validator stops the boot, as a malformed variable always has.

`AppConfig` still parses the moved variables, so a malformed one still stops the boot beside every other configuration mistake.

## Checks and expiry

A `Check` asks a provider whether the stored value works and answers a `Verdict`:

| Verdict | Recorded |
|---|---|
| `Working { expires_at }` | When it was checked and accepted; any refusal cleared; a stated expiry replaces a typed one, its warnings start over, and the move is audited as `credential.expiry_changed` by the system |
| `Refused(words)` | When it was checked, and the provider's words. The first refusal since it last worked tells operators |
| `Unavailable(reason)` | Nothing. The provider is down, unreachable, rate limiting, or a credential it is used with is missing, which says nothing about the value. Logged |

A verdict is about the value the provider saw. One that arrives after its value was replaced or cleared is dropped, so a slow check of the old key never marks its replacement refused, or working.

Checks run on demand (the settings screen's Check now, and right after a value is stored through the operator routes) and daily. Using a credential records too: `Credentials::record(name, value, verdict)` takes the value that was used, and an application's own clients may call it the same way. Every write GitHub accepts (an issue filed, a count commented) is recorded against `REPORTING_GITHUB_TOKEN` as working, and a `401`, or a `403` that is not a spent rate limit, as refused; a missing repository, a malformed request, and an outage are not the token's fault and record nothing. A check proves only what it asks, so a refusal met in use stands until a use works or the value is replaced: the GitHub check reads the repository, which says nothing of the issue write a filing was refused.

The daily pass is the `CheckCredentials` job, on its own `credentials` queue. `Builder::start` queues the first one unless one is already waiting, under an advisory lock so instances booting together queue one between them, and each pass queues the next a day later before it does anything else, so a pass that fails every attempt still leaves tomorrow's waiting. A warning that cannot be sent for one credential is logged and the rest are still sent. Register it on one process's worker:

```rust
.register(move |job: anubis::credentials::CheckCredentials| {
    let credentials = credentials.clone();
    async move { credentials.run_checks(job).await }
})
```

A pass checks every credential that declares a check and holds a value, then warns about expiries: once at 14 days, once at 7, and once at 1. A pass missed for a week sends the nearest warning alone rather than every one it skipped, an expiry nobody was warned about is warned at the last threshold, and moving an expiry forgets the warnings the old date earned.

Operators are every account whose platform roles grant `Platform::Credential.read`. Each warning is a notification (kind `credential.expiring` or `credential.failed`) linking to `/operator/credentials`, the starter's screen; `Builder::notification_href` names another.

## Events

The same news goes beyond the application through a `Relay` the application hands `Builder::relay`. It receives each `Event` on the connection that made the change, inside its transaction, so whatever it queues commits with the change and a rolled-back change relays nothing:

| Event | Kind | When |
|---|---|---|
| `Event::Changed` | `credential.changed` | A value set, replaced, or cleared, or an expiry moved, with who did it |
| `Event::Expiring` | `credential.expiring` | Each expiry warning, with the days left |
| `Event::Failed` | `credential.failed` | A provider's first refusal, with its words |

No event carries a value, and a name nobody declared is never relayed. `anubis::staff_channels::CredentialRelay` is the relay that posts them to the [staff channels](staff-channels.md) subscribed to them; it holds nothing, so it is handed to the builder before anything needs the store.

## The operator surface

`anubis::credentials::router` serves the routes an application mounts under `/platform`, behind `anubis::guard::layer`:

| Route | Grant | What it does |
|---|---|---|
| `GET /platform/credentials` | `read` | Every declared credential in declaration order, with its status, and the problems |
| `PUT /platform/credentials/{name}` | `update` | Stores `{ "value": "...", "expires_at": null }`, then checks it when the credential declares a check |
| `PUT /platform/credentials/{name}/expiry` | `update` | Replaces only the expiry; `{ "expires_at": null }` clears it |
| `POST /platform/credentials/{name}/verify` | `update` | Asks the provider now |
| `DELETE /platform/credentials/{name}` | `destroy` | Clears the value |
| `GET /platform/public-settings` | none | `{ "settings": { "NAME": "value" } }` for every public setting |

The grant is `Platform::Credential`, a framework subject only a platform role may name, so it never enters an organization's role vocabulary:

```yaml
operator:
  scopes: [platform]
  models:
    Platform::Credential: [manage]
```

An account without a platform role is answered `404`, the platform tier's opacity; an operator without the action `403`. An undeclared name answers `404`, a check the credential does not declare or a value it does not hold `409`, and a value its definition refuses `400`. Each write answers with the credential as every process now reads it, and with what a check said, including an unavailable answer that records nothing. A value stored is never answered as a failed save: a check that cannot be recorded is logged and answered as unavailable.

A credential reads as one status: `unset`, `unreadable` (sealed under a key the process answering does not have), `refused`, `expired`, `working`, or `unverified` (stored, and not accepted by a check, or declaring none).

The starter's screen is `/operator/credentials`, reached from the account menu by operators who hold the grant: one card per group, each credential with its status, its setting's value, its expiry, its last check, and who set it, with Replace, Check now, Set expiry, and Clear. Clearing waits five seconds before it can be confirmed, because a cleared secret cannot be read back.

In `@jalapenolabs/anubis`, the operator routes are `createAnubisPlatformApi()`'s, apart from the general `createAnubisApi()`, and `usePlatformCredentials(platformApi)` reads and changes them. An application whose operators work in a separate staff app builds the platform client only there, so its customer-facing build carries none of the operator routes ([api.md](api.md)).

## Rotating `ANUBIS_SECRET_KEY`

The previous key stays readable while every stored value is sealed again under the new one, so a rotation loses nothing:

1. Mint a key: `anubis secret generate`.
2. Deploy with the new key as `ANUBIS_SECRET_KEY` and the old one as `ANUBIS_PREVIOUS_SECRET_KEY`. Everything still opens, because the previous key is tried when the current one fails, and everything sealed from now on uses the new key. Startup warns while the previous key is set.
3. Once every process (the API, every worker, every replica) runs with both keys, and not before, run `anubis secret rotate` with the same environment. A process still on the old key alone cannot open what the rotation reseals: it keeps serving the value it last opened, lists the credential in `Credentials::problems`, and the screen reads it as `unreadable`, until it is redeployed with both keys. It seals every value the previous key opens again under the new one: the credentials, TOTP seeds, and outgoing webhook signing secrets. Running it twice writes nothing the second time. It lists any value neither key opens, which has to be set again by whoever owns it, and fails while there is one.
4. Remove `ANUBIS_PREVIOUS_SECRET_KEY` and redeploy.

`anubis::credentials::reseal_all` is the same pass as a library call, for an application binary that runs its own maintenance commands. An application that seals values into tables of its own reseals each with `anubis::auth::secret_box::reseal`, which answers the value under the current key, or nothing when it already is.

Replacing the key without keeping the old one beside it is still a one-way door: everything sealed under the old key stops opening, TOTP enrollments are discarded and their users enroll again, and every stored credential reads as unreadable until an operator sets it again.

A process that holds a value and then finds it sealed under a key it lacks keeps using the value it held, because serving a stale value beats switching billing or mail off. A process that boots without the key holds nothing to keep, and the credential reads as unset to it.

## Adopting the store in an application

An application stamped before the store opens it in its composition root and hands it to every consumer; the starter's `main.rs` shows each line:

1. Open the store after the migrations: `Credentials::builder(pool.clone(), &config, &roles).catalog(..).start().await`. Its first boot seeds every declared credential from the environment, so nothing has to be pasted in that day.
2. Build the mailer with `Mailer::from_credentials(&credentials)`, and mount auth with `auth::router_with(.., Options::new().credentials(&credentials))`.
3. Pass `&credentials` to `billing::router`, `billing::webhook_router`, `Reconciler::new`, `Subscriptions::new`, and `Wallets::new`, which now take it in place of reading Stripe from `&config`.
4. Register `CheckCredentials` on the worker, hand `Arc::new(credentials.clone())` to `reporting::github::GitHub` if the application files error reports, and `&credentials` to `reporting::Intake::builder` if it takes reports from browsers and people.
5. Mount `credentials::router` under `/platform`, add `/platform` to the dev server's proxy, grant the operator role `Platform::Credential: [manage]` in `config/roles.yml`, and regenerate the roles module.
6. Once the first boot has seeded the store, delete the moved variables from the deployment's environment. From then on the operator screen is where they change.
