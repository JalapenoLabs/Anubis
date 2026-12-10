# Staff channels

Operators want the events that matter in their own team channels: a new error report, a sign-up, a refused credential, a release going live. A staff channel is one Slack or Discord channel the deployment posts those events to, and `anubis::staff_channels` is the whole feature.

It is built in and blank: no channel exists until an operator adds one, any number may exist, and each chooses its own events from none. A team might keep one channel for errors and refused credentials and another for sign-ups and releases. A deployment that adds no channel posts nothing and pays one query of a table holding a handful of rows per event.

Staff channels are the operators' feed, on the platform tier. A team's own events reach its own Discord or Slack through [outgoing webhooks](webhooks.md), which share the message renderer and the declaration described below.

## A channel

| Table | What it holds |
|---|---|
| `staff_channels` | A channel's name, its service (`slack` or `discord`), its address as it is shown, the events it receives, whether it is live and why it was paused, and its delivery's own pacing |
| `staff_channel_deliveries` | One event's journey to one channel: the payload, the status, the attempts, the service's last answer, and when it was sent |

**The address is a credential.** Anyone holding a Slack or Discord webhook address can post to the channel, so the address is not kept in either table: it is sealed in the [credentials store](credentials.md) under `STAFF_CHANNEL_<id>` (`staff_channels::credential_name`), a name nobody declares. The store records and audits it like any other value and tells nobody about it: it is never relayed, never announced to operators, and never on the credentials screen, because the feature that owns it speaks for it. The row keeps the address as it is shown, the last path segment (the token) replaced by `…`, which identifies the channel and is useless for posting to it.

Addresses are held to the rules a chat webhook endpoint is: in production a Slack channel is exactly `https://hooks.slack.com/services/<team>/<bot>/<token>` and a Discord one exactly `https://discord.com/api[/v<n>]/webhooks/<id>/<token>` (or the `discordapp.com`, `ptb`, and `canary` hosts), checked again at every post. Outside production any `http` host is accepted, which is how the test suite points channels at local receivers and never calls either service. A deployment whose credentials come from the environment cannot add a channel (`409`), since an address has nowhere to be sealed.

## Events

`staff_channels::Events` is the registry: what a channel may subscribe to, in the order the settings screen lists it. The framework declares its own:

| Event | When | What the message says |
|---|---|---|
| `account.signed_up` | Any account is created: a registration, a first OpenID Connect sign-in, an accepted platform invitation, or the boot appointing the first operator | "New sign-up", with the address's domain and never the address |
| `organization.created` | Someone creates an organization through the tenancy routes, beyond the personal one every account starts with | "New organization: Acme", with who created it when they gave a name |
| `error_report.filed` | An [error report](reporting.md) is filed as a new issue, including a fault that came back after its issue was closed | "New error: [server] the database refused", linked to the issue |
| `error_report.recurring` | The hourly recheck tells an open issue how often its fault happened since | "Error recurring: ...", with the count since and in all |
| `credential.changed` | A declared credential is stored, replaced, cleared, or given a new expiry | "Stripe Secret key was replaced", and by whom |
| `credential.expiring` | A credential's expiry is 14, 7, or 1 days away | "Stripe Secret key expires in 7 days" |
| `credential.failed` | A provider refuses a credential for the first time since it last worked | "Error reports GitHub token was refused", with the provider's words |
| `release.live` | A version of the application goes live for the first time | "Release 1.5.0 is live", with the previous version |
| `user_report.submitted` | Someone sends [feedback or a bug report](reporting.md#feedback-and-bug-reports), in the transaction that stores it, whether or not a tracker files it | "New bug report" or "New feedback", with what they wrote (unless the intake announces reports without it), the page, the build, and the account's id, never an address |

A channel subscribes only to declared events. The lifecycle events of an application's models (`project.created`) are a team's business, and stay with webhooks.

### Declaring an event

An event of the application's own (a server ordered, an order refunded, a relay down) is declared in `staff_channel_events()` in the application's `backend/src/lib.rs`, with the same `anubis::webhooks::EventType` outgoing webhooks are declared with:

```rust
use anubis::chat::{ChatMessage, Tone};
use anubis::webhooks::EventType;

pub fn staff_channel_events() -> anubis::staff_channels::Events {
    anubis::staff_channels::Events::framework().declare(
        EventType::new("server.created", "Cloud server created", "A customer ordered a cloud server.")
            .render(|payload| {
                let name = payload["name"].as_str().unwrap_or("A server");
                ChatMessage::new(format!("{name} was ordered"))
                    .field("Region", payload["region"].as_str().unwrap_or_default())
                    .tone(Tone::Success)
            }),
    )
}
```

A declaration is the event type (`<subject>.<event>`, each half in snake case), the English label and the one-sentence description the settings screen shows, and optionally a renderer from the event's payload to one `anubis::chat::ChatMessage`. One `EventType` can be handed to both registries, so an event a team subscribes to by webhook and operators hear in their channel reads the same in both. An event declared without a renderer reads by its label, with the payload's top-level values as fields. A malformed type, a duplicate (the framework's own included), or the reserved `staff_channel.test` panics at boot. `main.rs` hands the same registry to the routes and the worker through `StaffChannels::builder(..).events(..)`.

Then emit it, in the transaction that caused it:

```rust
anubis::staff_channels::emit(connection, "server.created", &json!({ "name": server.name, "region": server.region })).await?;
```

`emit` is `webhooks::emit`'s sibling: it writes one `pending` delivery per live channel that subscribes to the event and queues their delivery, all on the caller's connection, so a rolled-back write posts nothing and a committed one never loses its message. It answers how many channels it reached.

## Delivery

`anubis::staff_channels::DeliverStaffChannel` runs on its own `staff_channels` queue, so a slow Slack never holds up an application's own work, and is registered on one process's worker:

```rust
.register(move |job: anubis::staff_channels::DeliverStaffChannel| {
    let staff_channels = staff_channels.clone();
    async move { staff_channels.deliver(job).await }
})
```

A run posts one message to one channel and then queues the next run. Three rules decide what that message is and when it goes.

**One run per channel, and only a run posts.** The channel's row names the run under way, taken under the row's lock, so two workers (or two processes) never post to one channel at once. An event's job never posts itself: when a run is posting or due, the event is left to it, and otherwise the job queues a run for when the event is due, ahead of one waiting for later (a burst's minute, a backoff), so news is never held behind another kind's minute and a burst's events still queue one later run between them. A run's job carries the run's id, so when a run fails part way (the database blips while it records a post) the queue's retry resumes it, posting again at worst. A run whose job is gone altogether is taken over by the next event once it is fifteen minutes overdue.

**Paced to the service.** Nothing is posted before the channel's `next_send_at`. Slack documents one message a second per channel for an incoming webhook, so every channel waits at least a second between posts. Discord reports its buckets in each answer's `X-RateLimit-Remaining` and `X-RateLimit-Reset-After`, and a post that spent the bucket waits for its reset. Either service's `429` waits its `Retry-After`, held to an hour at most. A run that has to wait queues the next run for that moment rather than holding a worker.

**A burst folds.** Each kind of event goes alone at first. Another of the same kind arriving within a minute of the last one posted waits for that minute to end, and everything of that kind that waited then goes as one summary:

> **Sign-up: 12 more in the last minute**
> New sign-up
> New sign-up
> ...
> and 2 more

A summary names the first ten events by their own titles. One event that waited alone goes as itself. Other kinds are not held back by a burst, and a test is never folded. In the log, a folded delivery reads `folded`, with the time its summary was sent.

**Every message is redacted.** The payload is passed through `reporting::redact` before it is stored, every string at every depth, a value under a secret-named key (`password`, `token`, `api_key`, the rest of redaction's list, and every field the application registered) masked whatever it looks like, and the rendered message (its title, body, fields, and link) passes through it again before it leaves, so an application's renderer cannot leak what it was handed: every shape [redaction](reporting.md#redaction) knows, the framework's and the application's, escaped or not, and every email address. Discord receives the message as one embed with markdown escaped and mentions suppressed, Slack as Block Kit with its control characters escaped; both are `anubis::chat::ChatMessage`'s rendering, the one outgoing webhooks use.

### When a post fails

| The service answers | Then |
|---|---|
| `2xx` | Sent (or folded); recorded against the address as working |
| `429` | Waits the `Retry-After`, which spends an attempt: a channel paced to its service never meets five in a row, so the fifth makes it `dead` and pauses the channel |
| `400`, `413`, `422` | The message itself was refused, and the same body would be again: that delivery is `dead`, the channel goes on |
| `401`, `403`, `404`, `410` | The address is dead (Slack's `invalid_token`, `action_prohibited`, `no_service`, `channel_not_found`, `channel_is_archived`; Discord's deleted webhook or wrong token): the delivery is `dead`, the channel is paused, and the refusal is recorded against the address |
| A `5xx`, a timeout, a connection refused | Retried on the job queue's curve (10s, 40s, 90s, 160s); the fifth failure in a row makes it `dead` and pauses the channel |
| Nothing: the event's renderer panicked | That delivery is `dead` and the channel goes on; the log names it by its label |

A channel is posted to in order, so while one post is failing nothing else goes ahead of it.

**A paused channel** receives nothing new, and what was waiting when it paused is `skipped`. When the framework pauses one, it records why (`pause_reason`, shown on the screen), audits `staff_channel.paused` as the system, and tells every operator who may read staff channels with one notification (`staff_channel.paused`) naming the channel and linking to the staff channels screen, `/operator/staff-channels` unless `Builder::notification_href` names another. An operator resumes it, which clears the reason; a test message still goes to a paused channel, so the fix can be proven before resuming.

Delivery statuses are `pending`, `failed` (another post is coming), `sent`, `folded`, `dead`, and `skipped`.

## A release going live

```rust
anubis::staff_channels::announce_release(&mut connection, env!("CARGO_PKG_VERSION")).await?;
```

Called once at boot, after the migrations, with the version the process was built with: the crate's own, or the contents of a version file the release writes, compiled in with `include_str!`. The `releases` table keeps every version once, and only the boot that records a version for the first time posts `release.live`. Instances booting together post it once between them, and an old instance restarting in the middle of a rollout posts nothing, which comparing against the last version recorded would get wrong. The starter calls it with its crate's version and logs a version it cannot record rather than stopping the boot.

## The credentials store's news

`anubis::staff_channels::CredentialRelay` is the store's [`Relay`](credentials.md#events). It holds nothing, so it is handed to `Credentials::builder(..).relay(..)` before anything needs the store, and posts `credential.changed`, `credential.expiring`, and `credential.failed` inside the transaction that made them. No event carries a value.

## The operator surface

`anubis::staff_channels::router` serves the routes an application mounts under `/platform`, behind `anubis::guard::layer`:

| Route | Grant | What it does |
|---|---|---|
| `GET /platform/staff-channels` | `read` | Every channel, oldest first, its address shown with the token hidden |
| `GET /platform/staff-channel-events` | `read` | The registry: `event_type`, `label`, and `description` of each event |
| `POST /platform/staff-channels` | `create` | Adds `{ name, kind, address, event_types }`, sealing the address |
| `GET /platform/staff-channels/{id}` | `read` | One channel |
| `PATCH /platform/staff-channels/{id}` | `update` | Changes any of `name`, `address`, `event_types`, `active`; the shown address sent back keeps the one it has |
| `DELETE /platform/staff-channels/{id}` | `destroy` | Removes it, its log, and its sealed address (the credential keeps its row, holding no value) |
| `POST /platform/staff-channels/{id}/test` | `update` | Queues a test message, answered `202` with its delivery |
| `GET /platform/staff-channels/{id}/deliveries` | `read` | Its delivery log, newest first, paged, each entry with its label and its message's title, redacted |

The grant is `Platform::StaffChannel` (`staff_channels::SUBJECT`), a framework subject only a platform role may name:

```yaml
operator:
  scopes: [platform]
  models:
    Platform::StaffChannel: [manage]
```

An account without a platform role is answered `404`, an operator without the action `403`, a name, address, or event the rules refuse `400` with the rule in the message. Adding, changing, and removing a channel are audited as `staff_channel.created`, `.updated` (with what moved, the address only as shown), and `.destroyed`, against `Platform::StaffChannel`, at the platform tier. `StaffChannels` is every operation as a Rust API too, for an application whose operators work in a console of its own.

In `@jalapenolabs/anubis`, the routes are `createAnubisPlatformApi()`'s, `usePlatformStaffChannels(platformApi)` reads the channels and the registry and adds, changes, removes, and tests them, and `usePlatformStaffChannelDeliveries(platformApi, channelId, page)` reads a log.

The starter's screens are `/operator/staff-channels` (every channel, a paused one in red with why), `/operator/staff-channels/new` (the service, a name, the address, and the events picked from the registry with their descriptions), and `/operator/staff-channels/:channelId` (the same fields saved in the top right; Send a test message, Pause or Resume, and Delete, which counts down five seconds, under Actions; and the delivery log). Operators who hold the grant reach them from the account menu.

## Adopting it in an application

The starter's `main.rs` shows each line:

1. Hand `anubis::staff_channels::CredentialRelay` to `Credentials::builder(..).relay(..)`.
2. Build `StaffChannels::builder(pool, &config, &credentials, &roles).events(staff_channel_events()).build()`, declaring the application's own events in `staff_channel_events()`.
3. Call `anubis::staff_channels::announce_release` at boot with the build's version.
4. Mount `anubis::staff_channels::router(staff_channels.clone())` under `/platform`, and register `DeliverStaffChannel` on the worker.
5. Grant the operator role `Platform::StaffChannel: [manage]` in `config/roles.yml` and regenerate the roles module.

## Roadmap

- **Retention**: deliveries accumulate, as webhook deliveries do; pruning belongs with the recurring-schedule work in [jobs.md](jobs.md#roadmap).
- **Translated messages**: a message is English, written by its renderer, as notifications are.
- **Reading only what a run needs**: each run reads every delivery its channel has waiting, which costs nothing for bursts of hundreds and grows with the square of one of tens of thousands.
