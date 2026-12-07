# Audit log

The audit log answers one question: who did what, and when. Bullet Train shipped it as a Pro module; here it is framework plumbing, on the same terms outgoing webhooks are, and it is on from the first request a stamped application serves.

Two properties are the whole design. **A recorded event commits with the write that caused it**, because `anubis::audit::record` writes through the caller's own connection. And **the table is append-only**: nothing in the framework updates or deletes a row, and no endpoint offers either. A log anybody can rewrite proves nothing, so there is no update surface to gate, no delete surface to audit, and no `updated_at` column to wonder about.

## What a row says

| Column | What it holds |
|---|---|
| `team_id`, `organization_id` | Where the act happened. At most one is set |
| `user_id`, `actor_name` | Who acted, and how they read at the time |
| `action` | The verb: a lifecycle action, or a framework verb |
| `subject_type`, `subject_id`, `subject_label` | What it happened to, and how that read at the time |
| `changes` | The fields that moved, as `{"field": {"old": ..., "new": ...}}` |
| `request_id` | The `x-request-id` of the request that did it |
| `ip_address`, `user_agent`, `reported_location` | Where the request came from; see [where an act came from](#where-an-act-came-from) |
| `connected_client` | The connected client the act was made through, when an MCP tool ran the route; see [acts a connected client made](#acts-a-connected-client-made) |
| `created_at` | When it was recorded: the moment the row was written, not the moment its transaction began |

**Names are copied, not joined.** A log that renders "(deleted user)" where a name belongs has lost the answer it exists to give, so `actor_name` and `subject_label` hold how both read at the moment of the act. A deleted account nulls `user_id` and leaves the name standing; a destroyed record leaves its label behind.

**At most one tenant column is set, and both may be empty.** A team-level act names its team. An organization-level act (renaming the organization, removing an organization member, dissolving a team) names its organization. An account-level act, such as a password change, names neither, because it happens outside every tenant the account belongs to. Dissolving an organization also names neither: the audit rows cascade from the organization they name, so naming it would delete the record of its own deletion, and the act lands in the actor's own log instead, which is the one place that outlives the organization.

**The log is ordered by when each act was recorded, on the database server's clock.** `created_at` defaults to `clock_timestamp()`, the moment the row is written, rather than `now()`, the moment its transaction began. A request that queues behind a lock, such as the organization row every tenancy change takes first, has begun its transaction before the request ahead of it commits; stamped from that start, its act would sort before the one it waited for although it took effect last, and the log's newest entry would not describe the state it left. Written after the act it waited for committed, it sorts after it, and the events one transaction writes sort in the order it wrote them. The listings show the newest first, so a reader meets that order in reverse. Being a clock, it can be inverted only by the server's clock stepping backwards between two writes, which a time daemon that slews rather than steps never does. `acts_are_ordered_by_when_they_were_recorded` in `audit_flow.rs` holds both halves, and `racing_grant_changes_land_whole_and_record_each_change_once` in the concurrency suite holds it for requests that really race.

## Recording

`anubis::audit::record` is the whole producer surface. A handler picks up the request's ambient facts with the `Context` extractor, attributes them to whoever acted, and describes the act with an `Event`:

```rust
async fn rename_team(
    member: TeamMember,
    context: audit::Context,
    Json(body): Json<NameBody>,
) -> Result<impl IntoResponse, ApiError> {
    // ... perform the rename inside a transaction ...
    audit::record(
        transaction,
        &context.by(&member.user),
        &audit::Event::new(audit::TEAM_RENAMED, "Team")
            .team(member.team.id)
            .subject(member.team.id)
            .label(&team.name)
            .changes(Changes::new().field("name", old_name, team.name.clone())),
    )
    .await?;
}
```

`Context` never fails to extract. Outside a served request there is no request id, and an event without one is still the truth about what happened; `Context::system()` is the same thing for a job or a sweep, and records a null actor. `Context::by_application` attributes an act to a platform application's token, which belongs to its team rather than to any member, so the actor is the application's name and no user id: naming a person who was not there would be worse than naming nobody.

`record` returns a query error rather than an error type of its own, for the same reason `webhooks::emit` does. The caller is already inside a Diesel transaction, and the failure should join the rollback of the write it belongs to.

## Actions

A scaffolded model records the bare lifecycle action and names itself in `subject_type`:

```
created      CreativeConcept
updated      CreativeConcept
destroyed    CreativeConcept
```

The framework's own surfaces record a dotted verb, and every one is a constant in `anubis::audit`:

| Constant | Action | Recorded when |
|---|---|---|
| `ORGANIZATION_CREATED` | `organization.created` | An organization is created, at signup or later |
| `ORGANIZATION_RENAMED` | `organization.renamed` | An organization is renamed |
| `ORGANIZATION_DESTROYED` | `organization.destroyed` | An organization is deleted |
| `TEAM_CREATED` | `team.created` | A team is created inside its organization |
| `TEAM_RENAMED` | `team.renamed` | A team is renamed |
| `TEAM_DESTROYED` | `team.destroyed` | A team is dissolved |
| `INVITATION_CREATED` | `invitation.created` | An invitation is sent |
| `INVITATION_RESENT` | `invitation.resent` | A pending invitation goes out again with a fresh link |
| `INVITATION_CLAIMED` | `invitation.claimed` | An invitation is accepted |
| `INVITATION_REVOKED` | `invitation.revoked` | A pending invitation is taken back |
| `MEMBER_ADDED` | `member.added` | Somebody joins by claiming an invitation |
| `MEMBER_ROLE_CHANGED` | `member.role_changed` | A member's roles are replaced, at one scope |
| `ROLE_CREATED` | `role.created` | An organization makes a role of its own |
| `ROLE_UPDATED` | `role.updated` | A role's name, colour, or permissions change |
| `ROLE_DESTROYED` | `role.destroyed` | A role is deleted, and everybody holding it loses it |
| `ROLE_REORDERED` | `role.reordered` | An organization's roles are put in a new order |
| `TEAM_ACCESS_CHANGED` | `team.access_changed` | What a team reaches of one kind of the organization's own records changes, recorded on the organization with the team as its subject; the change set is keyed by the kind, naming the records before and after. See [tenancy.md](tenancy.md#resource-grants) |
| `MEMBER_REMOVED` | `member.removed` | An administrator removes somebody else |
| `MEMBER_LEFT` | `member.left` | Somebody leaves of their own accord |
| `PASSWORD_CHANGED` | `password.changed` | An account rotates its password |
| `PASSWORD_TEMPORARY_SET` | `password.temporary_set` | An operator gives an account a temporary password |
| `MFA_ENROLLED` | `mfa.enrolled` | An account confirms a TOTP enrollment |
| `MFA_DISABLED` | `mfa.disabled` | An account turns its second factor off |
| `PASSKEY_ADDED` | `passkey.added` | An account registers a passkey |
| `PASSKEY_REMOVED` | `passkey.removed` | An account removes a passkey |
| `SESSION_REVOKED` | `session.revoked` | An account signs one of its sessions out |
| `ACCOUNT_DELETED` | `account.deleted` | An account is deleted |
| `AVATAR_UPLOADED` | `avatar.uploaded` | An account stores a new profile picture; `version` moves from the one replaced (or null) to the new one |
| `AVATAR_REMOVED` | `avatar.removed` | An account removes its profile picture; `version` moves to null |
| `AVATAR_REFUSED` | `avatar.refused` | An application's image screen refuses a profile picture, so nothing is stored; see [api.md](api.md#screening-uploaded-images) |
| `SESSION_CREATED` | `session.created` | An account signs in, by any path |
| `OAUTH_GRANTED` | `oauth.granted` | An account approves a connecting client, redirected to the consent screen or arriving with a device's code; see [oauth-server.md](oauth-server.md#audit) |
| `OAUTH_REVOKED` | `oauth.revoked` | A connection ends, from account settings, by the client's own revocation, or with every other connection when a temporary password is set or a password reset completes |
| `OAUTH_CODE_REUSED` | `oauth.code_reused` | A spent authorization code is presented again, revoking its grant |
| `OAUTH_REFRESH_REUSED` | `oauth.refresh_reused` | A rotated-away refresh token is presented again, revoking its grant |
| `OAUTH_DEVICE_CODE_REUSED` | `oauth.device_code_reused` | A device code is polled again after its exchange, revoking its grant |
| `SUBSCRIPTION_ITEMS_CHANGED` | `subscription.items_changed` | An application adds, resizes, or removes line items on a record's subscription through `billing::Subscriptions`; the change set carries `items` before and after as `{price, quantity}`. See [billing.md](billing.md#subscriptions-per-record) |
| `SUBSCRIPTION_CANCELED` | `subscription.canceled` | An application cancels a record's subscription; the change set is `cancel_at_period_end` or `status` |
| `WALLET_TOPPED_UP` | `wallet.topped_up` | A Checkout payment credits the wallet; the subject is the ledger entry (`WalletEntry`), the change set `balance_micros`. See [billing.md](billing.md#the-prepaid-credit-wallet) |
| `WALLET_RECHARGED` | `wallet.recharged` | An auto-recharge charge credits the wallet |
| `WALLET_REFUNDED` | `wallet.refunded` | A Stripe refund of a wallet payment is debited |
| `WALLET_REFUND_REVERSED` | `wallet.refund_reversed` | A refund that failed after its debit is credited back |
| `WALLET_AUTO_RECHARGE_CHANGED` | `wallet.auto_recharge_changed` | A person turns auto-recharge on, changes it, or turns it off; the change set is `threshold_micros` and `amount_micros` |
| `WALLET_AUTO_RECHARGE_FAILED` | `wallet.auto_recharge_failed` | A recharge is refused at Stripe and auto-recharge turns off, attributed to the system |
| `CREDENTIAL_SET` | `credential.set` | A value is stored under a credential's name where there was none, by an operator or seeded from the environment by the system; the subject is `Platform::Credential`, labelled with the name, at neither a team nor an organization. See [credentials.md](credentials.md#writing) |
| `CREDENTIAL_REPLACED` | `credential.replaced` | A credential's value is replaced. Never with the value: the only field a credential's change set names is `expires_at` |
| `CREDENTIAL_EXPIRY_CHANGED` | `credential.expiry_changed` | Only a credential's expiry moves; the change set is `expires_at` |
| `CREDENTIAL_CLEARED` | `credential.cleared` | A credential's value is cleared |
| `STAFF_CHANNEL_CREATED` | `staff_channel.created` | An operator adds a staff channel; the subject is `Platform::StaffChannel`, labelled with its name, at neither a team nor an organization. See [staff-channels.md](staff-channels.md#the-operator-surface) |
| `STAFF_CHANNEL_UPDATED` | `staff_channel.updated` | An operator renames a staff channel, changes its events or its address, or pauses or resumes it; the change set names what moved, the address only as shown, its token hidden |
| `STAFF_CHANNEL_DESTROYED` | `staff_channel.destroyed` | An operator removes a staff channel, its delivery log with it |
| `STAFF_CHANNEL_PAUSED` | `staff_channel.paused` | The framework pauses a staff channel whose service refused its address or which kept failing, attributed to the system; the change set is `active` |

The dot is what tells the two vocabularies apart at a glance, and it is why a scaffolded model's `created` can never collide with a framework verb.

The invitation verbs cover both kinds of invitation, told apart by `subject_type`: `Invitation` for a team or organization invitation, recorded on that tenant, and `PlatformInvitation` for an operator's invitation to the deployment, recorded on neither. Claiming a platform invitation creates the account, so that row's actor is the new account; a role the invitation carried is recorded beside it as `platform.roles_changed`. `password.temporary_set` names the operator as the actor and the account as the subject, with an empty change set like every credential event. See [tenancy.md](tenancy.md#the-platform-tier).

## Sign-ins

Every path that issues a session records `session.created` against the account, in the same transaction as the session: registering, a password, a password or emailed code completed by a second factor, an emailed code, a passkey, an OpenID Connect provider, and accepting an operator's invitation (`invitation`). They all pass through one function, so the record is complete rather than a convention each path has to remember, and no browser ever holds a session the log does not know about. That holds in either [session store](sessions.md): in Redis, which cannot join the transaction, the session is its last write and the cookie is issued only after the commit.

The change set carries one field, `method`, from nothing to one of `anubis::auth::SignInMethod`'s spellings: `registration`, `password`, `second_factor`, `email_code`, `passkey`, `oauth`. A create otherwise records an empty set; the method is the one fact the new session was created with that a reader needs. A password that meets a second-factor challenge records nothing until the code is accepted, because no session exists until then.

## Where an act came from

`ip_address`, `user_agent` and `reported_location` are copied from the request's `ClientOrigin` (see [server](server.md#client-origin)) onto every event recorded with a request's `Context`, so "where did this sign-in come from" has an answer long after the request log has rotated. A job, a sweep, or a router that is not hardened records none.

**The framework's listings never serve them.** The three fields are on `AuditEvent` for an application to read and are skipped when it serializes, so a team's admins reading the team log see what their members did and not where they connect from. An application that shows them, to an operator for instance, reads the fields itself and decides who may see them. An address is personal data in most jurisdictions, so showing one is a privacy-policy decision as much as a screen.

## Acts a connected client made

An MCP tool can run one of the application's own routes as the person its connected client acts for (see [mcp.md](mcp.md#running-the-applications-own-routes)). The route records what it always records, attributed to that person, and `Context` adds the client's name, as the person saw it at consent, in `connected_client`: the row reads as "Ada Lovelace, through Claude Code". It is copied rather than joined, like `actor_name`, so a revoked grant or a deleted client still reads. Every other act leaves it null. Unlike the origin columns, it is served by the listings: which program acted for a member is part of what they did, not where they connect from.

## Secrets

`Changes` never carries one, and not because anything strips it afterwards.

A scaffolded model's change set is computed by `Changes::between` from the serialized record, which is the same shape the REST API answers with and so holds nothing secret to begin with. This is also why no generated model needs per-field audit code: the diff is taken from the record itself, so a column `anubis scaffold field` adds is audited the moment it exists. The timestamps the database maintains are left out, since they move on every update and answer a question `created_at` already answers.

The avatar events follow the same rule. Their change set is the `version` token profile payloads already carry, never the image, and a refusal records an empty set: that a screen refused a picture is the record, and why is the application's to log, not the framework's.

The framework's own credential events record an empty change set. That a password changed is the whole of what an auditor needs; the password is not, and neither is the TOTP seed, the recovery codes, or the passkey. **The rule is that a secret is never serialized into a change set, not that it is removed from one.**

## Scaffolded models

Recording rides the shared create, update, and destroy functions the account handlers and the `/api/v1` handlers both call, which are the same seams webhooks emit from. So a record created through the browser and one created through a bearer token produce the same audit row, with a different actor, and a generated model carries one call per write instead of a scheme of its own:

```rust
let creative_concept = CreativeConceptView::one(connection, record).await?;
anubis::webhooks::emit(connection, team_id, CREATED_EVENT, &creative_concept).await?;
anubis::audit::record(
    connection,
    context,
    &anubis::audit::Event::created(MODEL, record_id)
        .team(team_id)
        .label(&label),
)
.await?;
```

The label is the record's `name`, which every scaffolded model has. On an update, the change set is `Changes::between(&before, &after)` over the Diesel record, so it names exactly the columns that moved. An update that only reconciled an association records an `updated` event with an empty change set, which is the same thing the webhook comment beside it says: an association reconciled above is a change the columns cannot see.

## Reading

Two routes, both read-only, mounted under `/account`:

| Route | Guard | What it lists |
|---|---|---|
| `GET /account/teams/{team_id}/audit-events` | team admin | Everything recorded in that team |
| `GET /account/audit-events` | signed in | The caller's own account events |

The team listing takes the administrator role for the same reason the Developers section does: it shows every member's activity, which is an administrative view of the team rather than an editorial one. A member without it gets `403`, a non-member gets `404` (the guard refuses before the role is read, so the team's existence is not revealed), and nobody at all gets `401`.

It pages on the standard `page`, `limit`, and `sort` parameters, newest first, and narrows on two filters:

```
GET /account/teams/{team_id}/audit-events?subject_type=CreativeConcept
GET /account/teams/{team_id}/audit-events?actor_id={user_id}&page=2
```

Both are exact matches rather than searches, because an audit log is read by following a thread ("what did this person do", "what happened to invoices") and a substring match would answer a different question less precisely.

The account listing is what makes the credential events readable. They belong to a person rather than a tenant, so the team listing cannot show them and this one can.

Neither route is on `/api/v1`. The log is an operator's view of one team, not part of the versioned public contract, so it stays where the account screens are.

## The screen

`/teams/:teamId/audit-log`, reachable from the team switcher's Manage section. One table: who, what, to what, when, and the change set. Time reads as "3 hours ago" with the exact moment in its tooltip, because a log is read by scanning; the change set is a count that unfolds into the fields that moved, rendered as JSON, because the honest rendering of a value the screen knows nothing about is the value.

The screen is gated on the resolved access the same way the endpoint is gated on the role, and it mirrors rather than replaces the server's answer: a member without the administrator role sees a sentence instead of a table that would have come back `403`.

## Roadmap

Deliberately out of scope for now, and each is its own decision:

- **Retention.** Rows accumulate forever today. Pruning belongs with the recurring-schedule work in [jobs.md](jobs.md#roadmap), and the policy (how long, per team or per plan, and whether an export precedes it) is a product decision rather than a framework default.
- **Export.** No CSV, no JSON download, no streaming endpoint. The listing is paginated JSON, which is enough to write one against.
- **An organization roll-up screen.** Organization-level acts are recorded from day zero and are readable through the database, but no endpoint or screen serves them yet. The rows exist so that the screen, when it lands, has a history to show rather than starting from that day.
- **Diffing associations.** A `super_select` change reads as an `updated` event with an empty change set, because the diff is taken from the record's own columns. Naming the association that moved needs the reconciliation step to report what it did.
- **Join models and the far side of a has-many-through.** Neither records, for the same reason neither emits a webhook: a join row is infrastructure, and the act worth auditing is the update to the model that owns the association.
