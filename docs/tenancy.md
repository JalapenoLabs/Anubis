# Tenancy, Teams, and Organizations

Anubis adopts Bullet Train's multi-tenancy model ("teams should be an MVP feature") and extends it two levels: Organizations sit above Teams, and SubTenants sit between them. Above all three sits the Platform, which is the deployment itself and is not a tenant at all.

## Entity model

```
User ─< OrganizationMembership >─ Organization
                                       │
                                       ├─< SubTenant
                                       │      │
User ─< SubTenantMembership >──────────┘      │
                                              │
User ─< TeamMembership >─ Team ───────────────┘  (nullable sub_tenant_id)
```

- **User**: a person who can log in. Owns credentials, profile, and preferences. Owns nothing domain-related directly.
- **Organization**: the top-level tenant. The billing and policy umbrella. It owns people and policy, and the records it shares across its teams; every other record is a team's.
- **SubTenant**: the tier that owns the work. GCP calls it a project, Jira calls it a project, GitHub calls it a repository, Linear calls it a workspace; the shape is the same every time. It belongs to exactly one Organization and holds its own membership and its own Teams.
- **Team**: the working tenant. Domain resources chain their ownership back to a Team, except the records an organization owns directly and shares with its teams (see [resource grants](#resource-grants)).
- **OrganizationMembership**: joins a User to an Organization, carrying an `access` level and a `suspended_at` marker. Organization-wide role grants hang off it.
- **SubTenantMembership**: joins a User to a SubTenant, carrying its own `suspended_at`. This is the explicit grant a guest reaches a sub-tenant through, and the sub-tenant's role grants hang off it.
- **TeamMembership**: joins a User to a Team. Domain resources are assigned to TeamMemberships, never directly to Users. This allows assigning work to invited people who have not signed up yet, and keeps assignments intact when a user leaves. The team's role grants, and grants on single records of the team, hang off it.
- **Role**: one of an organization's own roles, a named, coloured, ordered bundle of permission keys. Seeded from `roles.yml` and edited from there; see [runtime roles](#runtime-roles).
- **RoleGrant**: one role held through one membership, which is the grant's scope.
- **ResourceGrant**: one team's reach into the records its organization owns directly: every record of one kind, or one record of it.
- **Invitation**: created when someone is added to a Team or Organization by email. The emailed 256-bit token (hashed at rest, 14-day expiry) is the credential; whichever signed-in account holds it may claim, and claiming consumes the invitation. It offers roles by id. Team invitations pre-create the unclaimed TeamMembership and grant the offered roles on it, so the membership (id, grants, and any resource assignments) survives the claim intact; organization invitations create the OrganizationMembership at claim time and grant the roles their offer still names. Re-inviting an email replaces the pending invitation. Inviting takes `Tenancy::Membership.create` on the target, and the organization's managers may invite into any team in their organization. A manager can revoke a pending invitation, which discards the unclaimed membership with it; a claimed invitation no longer exists, so a claim cannot be taken back.

At signup, every user gets a personal Organization containing a default SubTenant ("Main") and a default Team ("General"), so solo use requires zero tenancy ceremony. The UI reveals organization complexity only when the user opts into it.

## The sub-tenant tier

The tier is optional in every sense that matters: an application that never surfaces it sees a complete ownership chain regardless, because every organization has a sub-tenant from the moment it exists, and an ownership chain that ends in `Team` keeps working exactly as it did. What the tier adds is a place for applications whose domain is organized around projects, repositories, or workspaces, where mapping that concept onto a Team collapses the tier the product is built around.

A Team's `sub_tenant_id` is nullable, and the two states are GitHub's split between an organization team and repository access:

- **Null** is an organization-level team, inherited by every sub-tenant in the organization. This is the state a team is created in, and the state every team was in before the tier existed.
- **Set** scopes the team to one sub-tenant, and it never leaks to another. A composite foreign key over `(sub_tenant_id, organization_id)` makes a team scoped to another organization's sub-tenant impossible in the schema rather than only in the queries that read it.

### Access resolution

`anubis::tenancy::resolve_sub_tenant_access` is the one function that answers who reaches a sub-tenant and with which roles, beside its two siblings for an organization and a team (see [who decides](#who-decides)). Nothing re-derives it: two call sites working the rules out for themselves would eventually disagree about who may read something, and a disagreement between two authorization paths is a data leak.

**A suspension is a deny.** It is checked before any grant and outranks every one of them, the organization administrator's bypass included, because a deny an admin bit silently ignored would not be a deny. A suspended organization membership cuts the member out of every tenant in the organization; a suspended sub-tenant membership cuts them out of that sub-tenant and the teams scoped to it. All three guards honor it.

Otherwise a path admits the caller when any of these hold, and the caller's roles there are the **union** of the default role and the grants of every path that applies. Permission is monotone in the roles held, so the union is exactly the strongest standing the caller holds across the tiers:

| Path | Rule |
|---|---|
| Organization administrator | The administrator role, granted organization-wide, bypasses the tier and reaches every sub-tenant in the organization |
| Full organization member | `access = full` cascades into every sub-tenant, with the organization-wide grants |
| Guest | `access = guest` cascades into nothing, and reaches only what was granted by name |
| Sub-tenant membership | An explicit grant, applying to full members and guests alike, since it can only add |
| Team | An organization-level team is inherited by every sub-tenant, with its team-wide grants; a scoped team reaches only its own. Those grants add their permissions but never rank |

Three consequences are worth stating rather than leaving to be discovered. An organization membership marked `guest` that also holds the administrator role is a contradiction an administrator can write, and the administrator role wins. A team membership grants reach whatever the member's organization access says, because putting somebody on a team is itself the explicit act: an administrator confining a guest to one sub-tenant scopes the team to it rather than leaving the team organization-level. And rank in a sub-tenant, with the administrator role there, comes from the organization-wide and sub-tenant grants alone: a team's grants add what they carry, but administering one team is not administering the sub-tenant, so a team administrator's rank there is what their wider grants give them.

The `SubTenantMember` guard is the first caller. It resolves the route's `{sub_tenant_id}` and answers `404` for a sub-tenant that does not exist and for one the caller cannot reach, byte-identical, so probing ids reveals nothing.

### Not built yet

The tier's foundation is the schema, the model, the resolution function, the guard, and the auto-created default. Still to come, tracked on [Anubis #93](https://github.com/JalapenoLabs/Anubis/issues/93):

- The scaffolder's template family for an ownership chain ending in `SubTenant`, and the equivalents of the three existing depth templates.
- Management endpoints and screens for creating, renaming, and deleting a sub-tenant, managing its roster, scoping a team to it, and setting `access` and `suspended_at`. Until they exist, an application writes those columns itself.
- The membership overview (`GET /tenancy/memberships`) does not yet group teams by sub-tenant.
- The last-admin invariant counts only administrators who are not suspended, since a suspended member reaches nothing, but nothing in the framework suspends anybody yet. The endpoint that does must take the same organization lock the other membership changes take, and refuse suspending the last administrator.
- Role grants at sub-tenant scope are read by the resolver and refused across organizations by the schema, but no endpoint writes them yet: they arrive with the sub-tenant roster endpoints. Until then an application writes `role_grants` rows naming the sub-tenant membership itself.

## The platform tier

The platform is the deployment. It is what the process is serving, there is exactly one of it, and it is nobody's tenant: an operator is not a member of every organization, they are above the question. So the tier has no entity, no roster, and no id in a route, and a role granted there lives on the user (`users.platform_roles`) rather than on a membership row.

A role reaches the tier only by naming it:

```yaml
operator:
  scopes: [platform]
  models:
    Sample: [manage]
```

That is the one scope which is not in the default set, and the reason is blast radius. Omitting `scopes` means every *tenancy* tier, so every role written before this tier existed keeps meaning exactly what it meant. A `default` role that silently became grantable over the whole deployment would be the worst possible default.

`anubis::guard::PlatformMember` is the guard. It admits an account holding any platform-scoped role and answers every other signed-in account `404`, byte-identical to a route that does not exist, for the same reason the tenant guards do it: an operator console that returns `403` has told a stranger it is there. Holding a platform role is admission; what an operator may do still comes from the compiled role set, so a handler calls `operator.require(Action::Update, "Sample")` exactly as a team handler does.

The framework guards two platform surfaces of its own: the deployment's credentials, on `Platform::Credential` (`anubis::credentials::SUBJECT`), and its staff channels, on `Platform::StaffChannel` (`anubis::staff_channels::SUBJECT`). Like the tenancy framework subjects they are namespaced so no model collides with them, and unlike them they are named only by platform roles, so they never enter an organization's role vocabulary: the starter's `operator` role grants both `[manage]`. See [credentials.md](credentials.md#the-operator-surface) and [staff-channels.md](staff-channels.md#the-operator-surface).

### Appointing the first operator

Every tenancy tier appoints administrators through somebody who is already one, and the platform has nobody. Two environment variables close the loop:

| Variable | Meaning |
|---|---|
| `ANUBIS_INITIAL_ADMIN_EMAIL` | The account that operates this deployment |
| `ANUBIS_INITIAL_ADMIN_PASSWORD` | The password, used only if the boot has to create the account |

`anubis::platform::ensure_initial_admin` applies them, and an application calls it once, right after its migrations. Both are validated when configuration loads, so a typo stops the boot beside every other configuration mistake rather than halfway through.

**The seed is a grant, never a reset**, which is what makes it safe to leave in a production environment:

- No account at that address: one is created with its email already verified (the deployment vouched for it, and there is no inbox to click a link in), its personal organization bootstrapped exactly as registration does it, and `operator` granted.
- An account without the role: the role is granted and **the password is not touched**, so the variable cannot become a standing override of somebody's chosen password, and a leaked deployment config is not a way into an existing account.
- An account that already holds it: nothing happens and nothing is written, including in the audit log.

Revoking is deliberately absent. Removing the variables leaves the operator in place, because a boot that silently demoted the only operator would lock the deployment out of itself. Every grant is recorded in the audit log as `platform.roles_changed`, attributed to the system, on neither a team nor an organization, exactly as a password change is.

### Bringing people in

After the first operator, an operator invites people, and that is the framework's half of an application's user manager. `anubis::platform::Accounts` is built once from the configuration and the mailer the auth router was given, and the application's operator routes call it; every method takes the `PlatformMember` the guard produced, which is both the proof the caller operates the deployment and who the audit log names. Which action each asks of `roles.yml` is the application's `operator.require(...)` before the call.

| Call | Effect |
|---|---|
| `accounts.invite(connection, &operator, &context, InviteRequest { email, platform_role })` | Writes an invitation, optionally carrying a platform role, and mails the link |
| `accounts.resend_invitation(connection, &operator, &context, invitation_id)` | Mails a fresh link with a fresh 24 hours; the previous link stops working |
| `accounts.revoke_invitation(connection, &operator, &context, invitation_id)` | Withdraws a pending invitation, so its link stops working |
| `platform::pending_invitations(connection, &list_params)` | The invitations neither accepted nor revoked, most recently sent first, paged |
| `accounts.set_temporary_password(connection, &operator, &context, user_id)` | Gives an account a generated password it must replace; see below |

**An invitation is a row, not an account.** `platform_invitations` holds the address, the role it will grant, who sent it (by id, and by a copied name that outlives their account), the SHA-256 of the emailed token, and when it was sent, expires, was accepted, or was revoked. The account is created when the invitee accepts, never before, so an address nobody answers for leaves no account, no personal organization, and no password anybody would have to invent. Until it is accepted, registering, an emailed code, and an OpenID Connect provider treat the address exactly as one nobody invited. Creating the account up front was the alternative, and it would make "pending" a property of an account, which a list of pending invitations then filters millions of accounts to find; here the list reads a partial index holding only the live rows.

**The rules**, each a sentence the operator reads rather than a constraint error:

- The address is normalized as registration normalizes it, and an address that already has an account is refused (`409`).
- One live invitation per address, held by a partial unique index that also decides two invites that race. A second invite is refused with a sentence that says to resend.
- A role must be one `roles.yml` lets the platform tier grant (`400` otherwise), checked against the same compiled file the guard admitted the operator with. It is granted when the account is created and recorded as `platform.roles_changed`, attributed to the new account.
- A link works for `INVITATION_TTL_HOURS`, 24. An expired invitation is still pending, says so through `PlatformInvitation::is_expired`, and a resend revives it.
- Resending or revoking an accepted or revoked invitation is refused (`409`). Resending to an address somebody registered meanwhile is refused too, and revoking is what clears it.
- Every decision holds the invitation row, so a resend racing an acceptance or a revocation reads the outcome rather than reviving it.
- Disposable-domain and corporate-only rules are not the framework's. An application that keeps one applies it before calling `invite`.

**The invitee's half is framework-owned**, mounted with the auth routes: `POST /auth/invitations/lookup` answers the address a live link was sent to, and `POST /auth/invitations/accept` takes the password (held to the registration policy), the optional time zone and locale a sign-up takes, creates the account with its **email verified** (opening the link proved the address) and its personal organization bootstrapped, marks the invitation accepted, and signs the account in exactly as login does, recording `session.created` with the method `invitation`. All of it commits in one transaction. The token travels in the body, never the path, because a path is what request tracing writes down. Unknown, used, revoked, and expired tokens answer the same `400` with the same sentence, both routes spend the credential-guessing budget, and an account created at the address after the invitation was sent is answered `409` rather than taken over. `useInvitation(token)` in `@jalapenolabs/anubis` drives the application's accept page.

The audit verbs are the tenancy invitation verbs on the subject type `PlatformInvitation`: `invitation.created`, `invitation.resent`, `invitation.revoked`, and `invitation.claimed`, on neither a team nor an organization.

### Temporary passwords

For the person who cannot sign in and cannot reach their inbox either. `accounts.set_temporary_password` generates a password (four groups of five characters from an alphabet without the ones people misread, about 99 bits), sets it, marks the account `password_change_required`, deletes every session the account had, revokes every OAuth grant it gave a connected client (each recorded as `oauth.revoked` by the operator), and records `password.temporary_set` with an empty change set, all in one transaction holding the account. It returns the password once as a `TemporaryPassword`, whose `Debug` prints a placeholder and whose memory is zeroed on drop; the operator hands it over by a channel they trust. It is never stored, mailed, logged, or audited.

The account then signs in normally, by password, and with its second factor if it has one, and the sign-in and `GET /auth/me` carry `password_change_required: true`. **Every other authenticated route answers `403` with the code `password_change_required`** until the account chooses a password of its own. The rule lives in the `CurrentUser` extractor, so it holds for every framework route, every guard built on it, and every application route that takes it, written yet or not. The exceptions take `SignedIn` instead, and there are two: `GET /auth/me`, so the SPA can see the flag, and `POST /auth/change-password`, which clears it. Signing out reads the cookie directly and was never gated. The realtime stream's `Subscriber` takes `CurrentUser`, so it stays closed until the password changes. A connected client is held to the same rule: setting the password already revoked every grant, `oauth_server::Bearer` answers any live token for a flagged account with the same `403` and the same code, and the consent screen cannot approve a new one because its routes take `CurrentUser`. See [oauth-server.md](oauth-server.md#the-resource-side).

Changing the password refuses a new password equal to the current one, which is what stops a temporary password from being "changed" into itself, and a password reset through the inbox clears the flag too. An account accepting an invitation sets its own password and never carries the flag.

Hashing it passes a gate of its own, one permit wide, because the auth router's gate is not reachable from an application. One computation at a time adds at most 19 MiB to what the deployment can be made to hold, and setting a temporary password is a rare act a handful of people perform.

### Not built yet

- Endpoints and a screen for listing operators and granting or revoking the role, and a screen for the invitations above. The primitives exist; the routes and the user manager are the application's, and the starter does not stamp them yet. Until it does, an application writes them, or writes `users.platform_roles` itself.
- Platform-scoped resources in the scaffolder. `anubis scaffold model` chains every model to a Team; a deployment-wide catalog is hand-written today.

## Ownership chain

Every scaffolded model declares its parent chain back to a Team, exactly like Bullet Train:

```
anubis scaffold model Goal Project,Team description:text_field
```

The chain drives everything: authorization scoping, nested routes, breadcrumbs, and the parent's show-view table. Tenant isolation is enforced by walking the chain, never by trusting a client-supplied id.

A chain may also end in the Organization, for records an organization owns directly and shares with its teams by choice. That root is the framework's today and not yet the scaffolder's: [resource grants](#resource-grants) states the rules and the pattern an application writes by hand.

Enforcement is extractor-based. A handler that takes `anubis::guard::TeamMember` (or `OrganizationMember`) gets, before its body runs: authentication (401), the route's `{team_id}` resolved against the caller's membership (404 for non-members, byte-identical to a nonexistent id, so probing reveals nothing), and permission checks via `member.require(Action::Update, "Project")` against the compiled role set (403). Routers provide the needed request extensions with `anubis::guard::layer(pool, roles)`. Scaffolded models resolve their parent chain to the owning team and ride the same primitives.

Selectable associations are scoped through generated `valid_*` methods on the model. `anubis scaffold field Project lead_id:super_select{class_name=TeamMembership}` writes `Project::valid_leads`, and these methods populate select fields and enforce the tenancy boundary on write, so a form can never smuggle in another tenant's record. See [scaffolding.md](scaffolding.md#belongs_to-one-record-one-foreign-key).

**Assign to a membership, never to a user.** That is Bullet Train's advice and it is the framework's: a membership exists from the moment somebody is invited, so a record can be assigned to a teammate who has not signed up yet, and it disappears with them when they leave. The framework owns the roster half of that, because `team_memberships` is a framework table an application crate cannot reach through its own Diesel query graph: `TeamMembership::valid_for_team` returns the team's memberships as `anubis::http::FieldOption` values, ordered by the label a person reads, and `TeamMembership::labels_for` reads the labels of a page of assignments in one query. A label is the member's name, falling back to their account email, then to the address their invitation was sent to.

## Roles and permissions

Two things, deliberately kept apart: the **vocabulary** of permissions is compiled, and an organization's **roles** are data.

### The vocabulary

Permission keys are declared once, in `config/roles.yml`, and compiled into both ends of the stack. Every model a tenancy role names contributes its four actions (`read`, `create`, `update`, `destroy`, or `manage` as shorthand for all four), and the framework adds its own three subjects. A model only a platform role names is the deployment's and stays out. **The file is the ceiling on what a tenant holds:** an organization's role carries only what some tenancy role in `roles.yml` grants, plus the framework's subjects (`RoleSet::grantable`), and the administrator, exempt from holding what they hand out, is held to that ceiling too, so no role an organization makes reaches past what the application wrote down. A key is spelled `<Subject>.<action>`, so `CreativeConcept.update` and `Tenancy::Membership.create`:

| Subject | Actions | Guards |
|---|---|---|
| `Tenancy::Membership` | `create`, `update`, `destroy` | Inviting; granting and revoking roles; removing members and revoking invitations |
| `Tenancy::Role` | `create`, `update`, `destroy` | Making, editing, reordering, and deleting roles |
| `Billing::Subscription` | `update` | Spending the organization's money: checkout, the portal, reconciling |
| `Tenancy::ResourceGrant` | `update` | Choosing which teams reach the records the organization owns directly; see [resource grants](#resource-grants) for what else it takes |

The framework's subjects are namespaced, which no scaffolded model can be, so an application's own `Subscription` never collides with the framework's. A framework subject takes only the actions it guards, and `roles.yml` naming another is refused at boot, because a switch that guards nothing would mislead whoever reads the role editor.

What the framework keeps with the administrator role instead is deliberate: renaming or deleting a tenant, creating teams, the audit log, webhook endpoints, and platform applications. A platform application's token acts as the team's administrator and a webhook endpoint receives every model's payload, so a role able to mint either could exercise, through it, permissions it does not hold.

1. The backend embeds the file at compile time (`include_str!`) and resolves it at boot through `anubis::roles::RoleSet`, which rejects unknown includes, inheritance cycles, unknown actions, an action a framework subject does not take, malformed names and colours, and a structural role narrowed with `scopes`, before the server takes traffic. `anubis::roles::Permission` is a key, typed.
2. `anubis roles generate-ts` emits the TypeScript module (`roles.generated.ts`): the vocabulary as `PermissionKeys` and the `PermissionKey` type, what each `roles.yml` role grants, and `can(permissions, action, model)`. Output is deterministic, and CI regenerates it and fails on drift.

`anubis roles check` validates the file standalone.

### Runtime roles

Each organization holds its own roles: rows in `roles`, each a name, a colour (`#rrggbb`), a position, and a set of permission keys drawn from the vocabulary. **Position is rank**: higher outranks lower, positions stay dense, and every organization has two structural roles:

| Role | Seeded from | Position | What makes it structural |
|---|---|---|---|
| Default | `default` | always `0` | Everybody who reaches a tenant holds it there, without a grant; it is never granted and cannot be deleted. Its permissions are editable |
| Administrator | `admin` | always the highest | Holds every framework permission on top of what `roles.yml` grants `admin`; its permissions are not edited, it cannot be deleted, and its holders are exempt from the hierarchy |

**The recommended roles.** The roles `roles.yml` declares are what each organization is offered, in declaration order, least senior first, so the file reads as the ladder it seeds. An organization converted by migration `000029` is the exception: its converted roles are ordered by key (see [the migration](#the-migration-from-role-keys)). An organization is created with its two structural roles (all registration and a platform invitation can build without the application's `roles.yml` in hand), and the rest are offered the first time the tenancy surface reads the organization's roles. `organizations.offered_role_keys` remembers what was offered, so a recommended role an organization deleted never comes back, and a role an application adds to `roles.yml` later arrives once, directly above the default role, where it outranks nobody an administrator already arranged.

**A seeded role follows `roles.yml` until it is edited.** Its key is kept, and each of its name, colour, and permissions follows that key's definition while the column is null. The first edit writes the value down, and from then on it is the organization's; the role editor offers to return permissions to the recommended set. Following is what lets a model scaffolded next month reach every organization's unedited roles without a data migration per model, and what makes a key removed from `roles.yml` grant nothing the moment the file says so. A stored permission key the vocabulary no longer holds grants nothing either: both fail closed.

`roles.yml` may give a role a display `name` and a `color`; without them a role reads as its key made readable, in a neutral grey. The framework grants the well-known `billing` key `Billing::Subscription.update` itself, so a file declaring `billing` with no grants of its own pays for the organization.

### Grants and their scope

A grant is one role held through one membership (`role_grants`), and **the membership is the scope**:

| Held through | Scope | Applies |
|---|---|---|
| An organization membership | `organization` | Organization-wide: the organization's own surface, and every sub-tenant the member's access cascades into |
| A sub-tenant membership | `sub_tenant` | In that sub-tenant |
| A team membership | `team` | In that team |
| A team membership, with a record | `resource` | On that one record of the team and everything nested under it |

`scope_type` and `scope_id` are generated from the holder rather than written, so they can never disagree with it. Composite foreign keys tie the role, the membership, and the team or sub-tenant to the grant's organization, which makes a grant across organizations impossible in the schema, and removing a membership removes its grants in the same statement: somebody removed and invited back starts from what the new invitation offers, never from a grant the old membership held. A grant on a record names an application row the framework cannot see, so it is never a foreign key; a grant naming a record of another team is inert, because a grant is only read through the membership of the team that owns the record in hand.

**An organization-wide grant does not reach into a team.** A team's roles are the team's to grant, which keeps a team's administrators in charge of it, and a team route admits and authorizes a member through their team membership alone. **The one exception is staffing:** an invitation into a team is judged by the inviter's standing in the team or organization-wide, whichever allows it, because an organization's managers staff its teams. An organization-wide manager can therefore bring anybody, themselves included, into a team with a role below their organization-wide rank that carries nothing they lack there; once in, changing that member's team roles takes standing in the team. Only a full member's or an administrator's organization standing staffs, or manages anything organization-wide: a guest invites only through a team they belong to, inviting into the organization answers a guest `403`, and a guest's organization-wide roles grant, revoke, remove, and edit nothing, so a delegated management permission never carries anybody past the guest boundary. **A narrow grant never reaches wider**: a record grant is read only for that record, a team grant only in that team.

### Who decides

Four functions decide reach and permissions, each answering `None` for a tenant or record that does not exist and for one the caller cannot reach alike:

| Function | Answers for |
|---|---|
| `resolve_organization_access` | The organization itself: its roster, its roles, its money |
| `resolve_sub_tenant_access` | One sub-tenant and the work it owns, under the rules above |
| `resolve_team_access` | One team, narrowed to the records in hand |
| `resolve_resource_access` | One record the organization owns directly, with `resolve_resource_scope` answering which of a kind's records a caller may list; see [resource grants](#resource-grants) |

Each returns an `Access`: the roles that apply there, highest first, the permissions they carry, `rank()` (the position of the highest that ranks there, which in a sub-tenant leaves out the team grants), and `can`, `require`, and `require_administrator`. The guards carry it (`OrganizationMember::access`, `TeamMember::access`, `SubTenantMember::access`), and a scaffolded model's `load_for_member` resolves the team with the record and its parents as the records in hand, so a role granted on a record reaches it and everything nested under it. `GET /tenancy/memberships` answers each organization and team with the same resolved access, which is what the browser draws its affordances from, and leaves out an organization whose membership is suspended and a team its member is not admitted to.

The platform tier is separate: a platform role is a key held on the account and asked about through `RoleSet::can`, and a platform application's token acts with the compiled `admin` grants.

### The hierarchy

Holding a role-management permission lets somebody change what others may do, so every change is held to four rules (`anubis::tenancy` keeps them in one module, and every endpoint asks the same question the same way):

1. **Nobody acts on a role at or above their own rank**: editing, granting, revoking, reordering, or deleting it. **Nobody changes the roles of, or removes, somebody who ranks at or above them**, and a pending invitation ranks with the highest role it offers, so revoking or replacing one (inviting the address again) answers to the same rule. Changing your own roles is held to the role rules alone, because a role below you whose permissions you hold gives you nothing you lack. Rank is measured where the change happens: organization-wide for a role's definition and an organization grant, in the team for a team grant, on the record for a record grant. A record grant is measured on that record alone: the framework cannot walk an application's ownership chain, so a grant on a parent record, which reaches its children when a scaffolded model loads them, does not count toward managing a grant on a child.
2. **Only what you hold can be given.** Every permission a role edit switches on, and every permission a grant or an invitation hands out through a role, must be one the actor holds there. Switching a permission off is held to the same rule, so an edit made from a stale screen cannot quietly undo somebody else's. A role applies wherever it is held, so an edit is held to what the editor holds organization-wide **and** in every team, record, and sub-tenant where they hold that role themselves: nobody raises their own standing in a team through an organization-wide permission. The default role is held everywhere and granted nowhere, so for it those places are every team the editor belongs to and every sub-tenant they were granted. An organization administrator is held to this too, in every team they do not administer.
3. **The administrator role is the top of the ladder, and exempt from it.** Its holders may act on any role, the administrator role included, which is how an administrator appoints the next one; nobody else grants, revokes, or edits it. Every organization keeps at least one organization-wide holder and every team at least one claimed team-wide holder (`409` otherwise), so role management can never be locked out of an organization.
4. **Every reorder states the whole ladder, and lifts nobody in a team.** A reorder names every role but the two structural ones, each once, highest first; anything else is refused (`400`), so two people reordering at once can never interleave into an order neither asked for, and no list can tie two positions. A list that would move a role at or above the reorderer is refused whole (`403`). A team's ladder is the organization's, so a reorder is also held to the reorderer's standing in every team they belong to, team-wide and on every record they hold a grant on: a list that would lift a role they hold there over one they could not already act on there is refused whole too (`403`), unless they administer that team.

**How these answer the ways a role editor gets abused:**

| Attempt | Answer |
|---|---|
| Editing a role below your own to add a permission you lack | Refused by rule 2 |
| Granting yourself, or inviting somebody into, a role carrying what you lack | Refused by rule 2, and by rule 1 for a role at or above you |
| Reordering a role above your own, or a partial list that ties positions | Refused by rule 4 |
| Editing the default role, which everybody holds, to raise everybody | Rule 2 limits the edit to what the editor holds, organization-wide and in every team and sub-tenant they belong to; and a member whose highest role is the default role ranks `0`, so a management permission on it grants, revokes, edits, removes, and revokes the invitations of nobody. `Tenancy::Membership.create` there still lets every member invite people into the default role, which is the organization's choice to make |
| Freezing the top: nobody may touch a role at or above their own | The administrator role is exempt, and appoints the next administrator |
| Removing the last holder of role management | The administrator role holds every framework permission, cannot be deleted, and always keeps a holder |
| Raising organization-wide or sub-tenant rank through a team or record grant | Rank is measured where the change happens; a narrow grant never reaches wider, and a team's grants never rank in a sub-tenant |
| Naming another organization's role, team, or membership | `404`, byte-identical to an id that does not exist |
| Sharing the organization's records with your own team to act on them through it | Refused: sharing a kind takes organization standing that reaches every record of it and holds every permission on it; see [resource grants](#resource-grants) |
| Two managers editing one role, or reordering, at once | Every role and grant change locks the organization row first and reads the actor's standing again under it, so the second is judged against what the first left behind. Claiming an invitation and deleting an account take the same lock (a departure locks every organization it touches, in id order), so a role deleted mid-claim lands wholly before or after it, and the administrator a departure promotes is chosen from the roster as it stands |

**Deleting a role** revokes it from everybody holding it, at once, through the cascading foreign key: holders keep their other roles and the default role, and each is told with the "roles changed" notification. The roles above close the gap.

**Every change is audited** in the transaction that makes it: `role.created`, `role.updated`, `role.destroyed`, and `role.reordered` on the organization, and `member.role_changed` on the tenant the grant is in, each naming roles as they read at the time.

### The migration from role keys

Migration `000029` converts an application's `roles TEXT[]` grants, the `roles.yml` keys its memberships and invitations hold, into runtime roles: each organization gets a role for every key its people held, plus the two structural roles, all following `roles.yml`; each key a membership held becomes a grant of that role at the membership's scope; an organization invitation's keys become its offer; and the columns are dropped. Nothing is lost and nothing is gained but the default role every member holds, and a team administrator's key reaches a sub-tenant with every permission it carried there, without ranking as the sub-tenant's administrator. Between the two structural roles, the converted roles are ordered by key, because the migration cannot read `roles.yml`, so a migrated organization's ladder can differ from a fresh one's (in the starter, `billing` lands below `editor`); rank is what the hierarchy is measured in, so an administrator reorders them once after upgrading. The migration rewrites the membership and invitation tables in one transaction under `ACCESS EXCLUSIVE` locks, which every guard waits on, so it runs in a maintenance window that grows with the membership count. `anubis/tests/roles_migration_flow.rs` pins every legacy shape (administrators of both tiers, team-only members, guests, suspended members, sub-tenant grants, invitations in flight).

Going back narrows and never widens: a role maps back to its key only while it still means exactly that key, so one the organization made or edited is dropped rather than widened, and a record grant is dropped rather than widened to its team.

## Resource grants

Most records belong to a team and are reached through it. Some belong to the organization itself, a fleet of machines or a shared catalog, and are shared with its teams by choice: teams A and B reach every machine in the organization, team C reaches three of them. A **resource grant** is that choice, one row (`resource_grants`) giving one team every record of a kind in the organization, or one record of it. A grant is reach, never a role: what a member may do with a record they reach still comes from their roles.

`kind` is the model the records are, spelled as `roles.yml` spells it, so the permissions a member holds on them are `<kind>.<action>` like any model's. A kind-wide grant takes in the records added later, of that kind and in that organization only. The team is tied to the grant's organization by a composite foreign key, so a grant naming another organization's team is impossible in the schema, and deleting a team deletes its grants with it.

### Who reaches an organization's record

`anubis::tenancy::resolve_resource_access` is the one function that answers, beside the three tenant resolvers, and nothing re-derives it. **A suspension is a deny**, checked first: a suspended organization membership reaches nothing in the organization, and a team the caller is suspended from through its sub-tenant shares nothing with them. Otherwise a record of kind `K` is reached along any of these paths:

| Path | Rule |
|---|---|
| Organization administrator | The administrator role, granted organization-wide, reaches every record the organization owns |
| The organization's roles read the kind | A full member whose roles that apply organization-wide, the default role among them, carry `K.read` reaches every record of `K` |
| A team granted the record | A claimed member of a team granted every record of `K`, or this one, reaches it |

**Reaching is holding.** What decides organization-wide reach is what the caller may do organization-wide, the same `Access` every role change is held to: a role can only be granted, edited, or offered by somebody who holds what it carries there, so managing roles never hands out reach its actor lacks. The consequence is deliberate: holding people to what their teams were granted means leaving `K.read` off the roles that apply to them organization-wide, and the default role first, since it applies to every full member. A default role that reads machines lets every full member read every machine, exactly as its permissions say. A guest's organization standing reaches nothing here, as it reaches no sub-tenant, and neither does the default role for somebody who belongs only to teams: both reach what a team they were put on was granted.

On a record the caller reaches, the roles that apply are the default role, the organization-wide grants (for a full member or an administrator, since the record is the organization's own surface), and the team-wide grants of every team of theirs granted the record. **A team's grants add permissions but never rank**, exactly as in a sub-tenant: rank and the administrator role there come from the organization-wide grants alone, so reach through a team never makes anybody senior anywhere. A grant on one of a team's own records is about that team's records and never applies here.

The record's organization is read off the record's own row, never the request:

```rust
let resource = OrganizationResource {
    kind: "Machine",
    organization_id: machine.organization_id,
    id: machine.id,
};
let access = anubis::tenancy::resolve_resource_access(connection, roles, user.id, resource)
    .await?
    .ok_or_else(ApiError::not_found)?;
access.require(Action::Update, "Machine")?;
```

A list asks `resolve_resource_scope(connection, roles, user_id, organization_id, kind, action)`, which answers `ResourceScope::Every` or `ResourceScope::Only(ids)` for the records the caller may take that action on, and `None` for a caller with no standing in the organization at all (no membership and no team granted anything of the kind), which a list route answers `404` like an unreachable tenant. `Every` means every record of the kind in that organization, so the query filters by the organization either way.

### Who may share

Holding `Tenancy::ResourceGrant.update` is not enough on its own. A team granted a kind acts on its records with its own roles, its administrators with everything the administrator role carries, and its administrator's platform tokens with the compiled `admin` grants, so a grant hands the team, at most, every permission on the kind a tenant may hold. **Choosing which teams reach a kind therefore takes organization standing that reaches every record of it and holds every one of those permissions** (the kind's share of `RoleSet::grantable`); an administrator is exempt from holding, as everywhere. That is hierarchy rule 2, "only what you hold can be given", asked of the whole kind at once. The hierarchy's ranks do not apply, because a grant is neither a role nor a member.

| Attempt | Answer |
|---|---|
| A team's administrator sharing a kind with their own team | Refused: a team standing counts for nothing here, and a team-only member does not reach the organization's grants at all (`404`) |
| A delegate holding the sharing permission and reading the kind, but not changing it | `403`: sharing takes every permission on the kind |
| Granting yourself, editing, or offering a role that reads the kind, to reach records you do not | `403` by hierarchy rule 2: reach is what you hold, so the role carries what you lack |
| Editing the default role to read the kind, then sharing | Every full member now reads every record, which is what the edit says; sharing still takes every permission on the kind, which reading alone is not |
| A guest holding delegated permissions organization-wide | A guest's organization standing reaches and shares nothing |
| Naming another organization's record or team | `404`, byte-identical to an id that never existed |
| Raising rank or the administrator role through a team's reach | A team's grants never rank and never carry the administrator role |
| A kind-wide grant reaching another organization's records, or another kind | It covers one kind in one organization; the resolver, the token helpers, and the list scope each filter both |

### The endpoints and the screen

`PUT /tenancy/organizations/{organization_id}/teams/{team_id}/resource-grants/{kind}` states the end state for one team and one kind: `{"every": true, "resource_ids": []}` for every record, `{"every": false, "resource_ids": [...]}` for specific ones (at most 1,000), or both empty for nothing. Both fields are required and an unknown one is refused (`422`), so a stale client is never read as "nothing"; asking for both answers `400`. The change runs under the organization's lock with the caller's standing read again there, holds the team `FOR KEY SHARE`, and holds every named record `FOR KEY SHARE` through the kind's own lookup, so two changes are ordered and the second is judged against what the first left behind. A record or team that is not this organization's answers `404`. A change that leaves what the team reaches as it was records nothing, clearing a grant whose record was deleted since included; one that moves it records `team.access_changed` on the organization, the team as its subject, the change set naming the records by name before and after (`{"Machine": {"old": {"every": false, "resources": ["Rack 1"]}, "new": {"every": true, "resources": []}}}`).

`GET /tenancy/organizations/{organization_id}/resource-grants` answers every member with the kinds the application shares, each marked `reaches` and `may_manage` for the caller, and, for the kinds the caller reaches, teams and their grants with the records named; a record's name never reaches a member who could not open the record. An administrator or a sharer is shown every team, since any of them is a target; anybody else is shown the teams that admit them, as the membership overview shows them, so no team a suspension cut them out of is named. Its reads lock nothing, so it never waits on a record being deleted. `GET .../resource-grants/{kind}/options?search=` offers a sharer the organization's records, fifty at a time.

The screen is `/organizations/:organizationId/access` in the starter, reached from a card in the organization's settings that appears once the application registers a kind (before then the route sends the browser back to the settings): one card per team, one choice per kind (nothing, every record, or only these, picked by name), saved in the top right. A kind the viewer does not reach is listed with the reason beneath it, and one they may not share is shown locked with its reason, never hidden. `@jalapenolabs/anubis` carries the pieces: `ResourceGrantEditor`, `useResourceGrants`, `useResourceOptions`, `draftOf`, `changeOf`, and `isSameGrant`.

### Every surface asks the same function

| Surface | How it reaches an organization's record |
|---|---|
| Session routes | The application's loader reads the record and calls `resolve_resource_access` |
| `/api/v1` | A token acts as its team with the compiled `admin` grants: `caller.require(...)`, then `team_reaches_resource(connection, &caller.team, resource)`, and `team_resource_scope` for a list |
| MCP tools | A tool calls `resolve_resource_access` with `call.caller.user`, so a connected client reaches what the person does |
| Realtime | `/realtime` never serves a `resource:` channel; the application's stream endpoint calls `resolve_resource_access` before `Channels::stream` |
| Team-owned records | Untouched: `resolve_team_access` never reads a resource grant, so a grant cannot widen a team-owned record's reach |

### Records that go away

A grant names an application record by id and is never a foreign key, so deleting the record leaves the grant behind. **It is inert**: access is only ever resolved with a record in hand, and a record id is never issued twice. The listing leaves it out. An application's delete still calls `anubis::tenancy::forget_resource(connection, kind, id)` in its own transaction, **after** the delete: a grant being written at the same instant holds the record `FOR KEY SHARE`, so the delete waits for it to commit and the forget then sees it, while a delete that got there first leaves the grant to find no record and answer `404`. `anubis/tests/concurrency_flow.rs` races both orders.

### Writing an organization-owned model

The scaffolder's ownership chains end in `Team` today, so a model the organization owns is written by hand. `anubis/tests/support/machines.rs` is a complete worked example, every surface included.

1. **The table** carries `organization_id UUID NOT NULL REFERENCES organizations (id) ON DELETE CASCADE`, indexed, and nothing about teams.
2. **`roles.yml`** names the model under the roles that work with it, as any model is named. Leaving `read` on it off the default role is what lets teams be held to what they were granted: the default role applies to every full member organization-wide, and a role that `includes: [default]` carries what it carries.
3. **A `ResourceKind`** describes the table to the framework: `name()` is the model, `find` answers the named records the organization owns with their names, one entry per record, and locks them `FOR KEY SHARE`, `labels` answers the same without locking, for reads, and `options` answers a picker's page, matching what a person typed literally (escape `%`, `_`, and the escape character before `LIKE`). Another organization's id is left out exactly as a missing one is.
4. **Register the kind**: mount `anubis::tenancy::router_with(..., anubis::tenancy::Options::new().resource_kind(Machines))` where `router` was mounted. `router` is `router_with` with no kinds, and a kind `roles.yml` does not name as a model panics at composition.
5. **Load through the resolver** on every surface, as the table above says, and answer `404` for `None`.
6. **Delete, then forget**, in one transaction. `forget_resource` reads the grants by kind and record through an index of their own.
7. **Audit on the organization** (`audit::Event::...organization(organization_id)`), since the record is no team's.

**A model authorized through a shared record is not supported.** Sharing a kind is held to every permission on that kind, so a child nested under a shared record and acted on with the access resolved for its parent would reach a team with the child's permissions, which the sharer was never held to. Organization-owned models are one level deep until the scaffolder's family lands with a way to name the subjects a kind carries ([#147](https://github.com/JalapenoLabs/Anubis/issues/147)).

### Not built yet

- The scaffolder's template family for an ownership chain ending in `Organization`, at every depth, tracked on [Anubis #147](https://github.com/JalapenoLabs/Anubis/issues/147).
- A role granted on one organization-owned record ("Moderator on this machine"). `role_grants` holds record grants through team memberships, which is the check (`role_grants_resource_in_team`) that would widen to organization memberships for it.
- Outgoing webhooks for organization-owned records: endpoints are subscribed per team, and such a record belongs to none.
- A notice to a team's members when what it reaches changes, and an organization roll-up screen for the audit log, where `team.access_changed` is recorded and readable through the database meanwhile.

## Managing tenants

Tenancy is manageable from the API, not only at signup. The routes mount under `/tenancy` alongside the membership overview and the invitation endpoints:

| Route | Who | Effect |
|---|---|---|
| `POST /tenancy/organizations` | any signed-in user | Create an organization with its default team; the creator administers both |
| `PATCH /tenancy/organizations/{organization_id}` | org administrator | Rename the organization |
| `DELETE /tenancy/organizations/{organization_id}` | org administrator | Delete the organization, its teams, and their records |
| `POST /tenancy/organizations/{organization_id}/teams` | org administrator | Create a team, with the creator as its administrator |
| `DELETE /tenancy/organizations/{organization_id}/teams/{team_id}` | org administrator | Delete a team and its records |
| `GET /tenancy/organizations/{organization_id}/members` | org member | The organization roster, outstanding invitations included |
| `PATCH /tenancy/organizations/{organization_id}/members/{membership_id}` | `Tenancy::Membership.update` | Replace a member's organization-wide roles |
| `DELETE /tenancy/organizations/{organization_id}/members/{membership_id}` | `Tenancy::Membership.destroy` | Remove another organization member |
| `POST /tenancy/organizations/{organization_id}/leave` | org member | Leave the organization |
| `DELETE /tenancy/organizations/{organization_id}/invitations/{invitation_id}` | `Tenancy::Membership.destroy` | Revoke any pending invitation in the organization |
| `GET /tenancy/organizations/{organization_id}/roles` | org member | The roles, the vocabulary, the keys of it a role can be given (`grantable`), and the caller's standing |
| `POST /tenancy/organizations/{organization_id}/roles` | `Tenancy::Role.create` | Make a role, directly above the default role |
| `PATCH /tenancy/organizations/{organization_id}/roles/{role_id}` | `Tenancy::Role.update` | Rename, recolour, or change a role's permissions |
| `DELETE /tenancy/organizations/{organization_id}/roles/{role_id}` | `Tenancy::Role.destroy` | Delete a role, revoking it from everybody |
| `PUT /tenancy/organizations/{organization_id}/role-order` | `Tenancy::Role.update` | Put the roles in a new order |
| `GET /tenancy/organizations/{organization_id}/resource-grants` | org member | The kinds the application shares, the teams, and the grants of every kind the caller reaches |
| `PUT /tenancy/organizations/{organization_id}/teams/{team_id}/resource-grants/{kind}` | `Tenancy::ResourceGrant.update`, and every permission on the kind | Replace what one team reaches of one kind |
| `GET /tenancy/organizations/{organization_id}/resource-grants/{kind}/options` | the same | The organization's records of a kind, for a picker |
| `PATCH /tenancy/teams/{team_id}` | team administrator | Rename the team |
| `GET /tenancy/teams/{team_id}/roles` | team member | The organization's roles, with the caller's standing in the team |
| `PATCH /tenancy/teams/{team_id}/members/{membership_id}` | `Tenancy::Membership.update` | Replace a member's roles in the team, or on one record of it |
| `DELETE /tenancy/teams/{team_id}/members/{membership_id}` | `Tenancy::Membership.destroy` | Remove another member |
| `POST /tenancy/teams/{team_id}/leave` | team member | Leave the team |
| `DELETE /tenancy/teams/{team_id}/invitations/{invitation_id}` | `Tenancy::Membership.destroy` | Revoke a pending team invitation |

Team-scoped routes take the `TeamMember` guard, organization-scoped routes take `OrganizationMember`, and sub-tenant-scoped routes take `SubTenantMember`, so the discipline is the one every ownership chain follows: `401` when signed out, `404` when the caller is not a member (byte-identical to a nonexistent id), and `403` when a member lacks the permission or the hierarchy refuses. Dissolving a team is an organization act rather than a team act, which is why deletion is nested under the organization: a team's own administrators run the team, and the organization decides whether the team exists.

Roles are replaced wholesale rather than patched, so a request states the end state (`role_ids`) and two managers editing the same member cannot interleave into a set neither asked for. Because an empty list is a real answer, revoking everything at that scope, `role_ids` is required and the body refuses unknown fields (`422`), as an invitation's does: a stale client's `{"roles": [...]}` is refused rather than read as "none". Every id must be one of the organization's roles (`404` otherwise, whoever's it is), every role added is held to the hierarchy, and an empty list leaves the member with the default role alone.

A tenant's name is one to a hundred characters and carries no control characters. The length is a display bound; the control characters are refused because the name is rendered into an invitation's subject line, where a line break is at best a display bug and at worst an attempt at a header of the caller's own. An invited email address goes through the same validation registration uses, for the same reason. The mail layer encodes whatever it is given, so both are the second lock rather than the only one.

Inviting sends mail to an address the request names, and re-inviting is allowed, so the endpoint charges the same per-recipient inbox budget a password reset charges: five an hour per address, across every surface, since the application builds one limiter and passes it to both routers. The charge lands after the inviter is shown to administer the target, so no signed-in account can spend a stranger's budget. See [rate limiting](api.md#rate-limiting).

The two rosters answer the two levels. A team roster row is a TeamMembership, so an invited person already holds one and carries the `invitation_id` an admin revokes. An organization roster row is either an OrganizationMembership or an invitation that has not created one yet, which is why its `membership_id` is null exactly when `pending` is true. Team invitations belong to their team's roster rather than to the organization's, so each place is listed once.

Both levels are left the same way: `leave` releases the caller's own membership, and removing somebody else is an admin act with its own route, so a request can never mean both. Trying to remove yourself answers `400` and names the leave route. Leaving an organization releases the organization membership and nothing else; the teams inside it are separate memberships, left team by team, because a person working in one team without standing in its organization is a state the model already has (a team-only invitation produces exactly that).

### Invariants

**A team always keeps at least one claimed administrator**: a claimed member holding the administrator role team-wide. Taking the role from the last one, or the last one leaving, answers `409 Conflict`: the request is well formed and only the current state refuses it, which is exactly what `409` says. Unclaimed memberships never count, because an invitation is not a person, and neither do suspended ones, because a suspended member reaches nothing they could administer.

The rule is enforced after the change rather than before it, inside a transaction that first locks the organization's row, then the team's. Both halves matter. Counting afterwards means one rule covers demotion, removal, and leaving alike, and the transaction rolls the change back when it fires. Locking means two administrators acting at the same instant are ordered rather than each reading the other as the one who remains and both committing, which is the one way a team could have been left with nobody able to administer it, and the caller's standing is read again under the lock, so a manager demoted a moment ago is judged by the standing they have now. Every role and membership change in an organization takes the organization's row first, in one order everywhere, because two transactions each locking the other's next row deadlock, and a deadlock is a `500` where a `409` belongs.

So removing another member normally cannot break the rule, since the caller outranks the member being removed, and the one case that can reach the `409` is a caller whose own administrator role was taken by a request that committed while theirs was in flight.

**An organization keeps an administrator under the same rule**, enforced the same way: the holders of the administrator role organization-wide. The last one cannot step down or leave, and gets the same `409`. The way out of a personal organization is therefore to appoint someone or to delete it, not to walk out of it and leave it unreachable. Account deletion is the one path that cannot refuse, and it appoints instead (below).

**Nothing marks the organization created at signup as special.** Its admin may rename it or delete it like any other. Introducing a "personal" flag purely to forbid one deletion would add a permanent concept to the model in order to protect a state that a user rebuilds with a single `POST /tenancy/organizations`. A user with no organization is a valid, recoverable state; a schema concept nobody else needs is not.

### Cascade semantics

Deletion cascades, deliberately. The framework's migrations declare `ON DELETE CASCADE` from `organizations` to sub-tenants, teams, memberships, and invitations; from `sub_tenants` to their memberships and to the teams scoped to them; and from `teams` to memberships, invitations, platform applications, and resource grants. A table of records the organization owns directly references `organizations (id) ON DELETE CASCADE` the same way. The scaffolder's living templates declare the same on the ownership chain: a team-owned table's `team_id` references `teams(id) ON DELETE CASCADE`, and a nested model cascades from its parent. So deleting a team deletes the records that chain to it, and deleting an organization deletes its teams first.

Cascade is the right default here because the ownership chain already means "this record exists inside that team". Restrict would force a caller to empty a team by hand through endpoints that may not exist yet, and orphaning is not an option since a record with no team has no tenant and therefore no reachable authorization. An application that deliberately declares a restricting reference of its own is respected rather than overridden: the delete answers `409 Conflict` telling the caller to remove those records first, instead of failing as a `500`.

### Account deletion

Deleting an account is terminal and must always succeed, so it settles what the user leaves behind instead of refusing. In the same transaction that removes the user, the framework:

1. Deletes the user's organization, sub-tenant, and team memberships.
2. Deletes every organization nobody can reach any more, meaning no organization memberships, no claimed team memberships, and no sub-tenant memberships remain anywhere in it. This is what keeps a personal organization from outliving its only member, and what stops a guest's project being deleted out from under them.
3. Keeps every surviving organization and team administrable. One that still has members but lost its last administrator grants the administrator role to its longest-standing remaining member who can use it: never a suspended one, who reaches nothing, and in an organization a guest only when no full member remains, since the role carries its holder past the guest boundary. If no organization member can take it, and the organization lives on through its teams or its sub-tenants, the longest-standing member of either who holds no organization membership gains one and the administrator role, teams first. When everybody left is suspended, the role still goes to the longest-standing of them, full members first, and to the longest-standing claimed member of a team: it gives nothing while the suspension holds, and without it nobody could ever grant the role again once a suspension is lifted.

A surviving team with no members left is kept rather than deleted: it still owns application records, and an organization admin can delete it or invite people back into it. The invariant the interactive endpoints defend by refusing, this path defends by succeeding.

## Billing

Subscriptions attach to the Organization, not the User and not the Team: its one plan subscription, and a subscription for each of its records an application sells per record. Plans live in `config/billing.yml`, an organization with no plan subscription is on the free plan, and Stripe is the system of record for money. See [billing.md](billing.md).

Tenancy meets billing in one place: **the `seats` limit is enforced when an invitation is created.** An invitation that would put the organization over its plan's seats answers `409` with a message naming the plan. A seat is a person counted once, by email address, across organization memberships, claimed team memberships, and invitations still claimable, so somebody in three teams pays for one seat and re-inviting an existing member costs nothing. The check runs inside the transaction that writes the invitation, under the same organization lock the last-admin rule takes, so two admins inviting at the same instant are ordered rather than each seeing room for one more.

Every membership change (invite, claim, revoke, remove, leave, delete a team) also queues the job that tells Stripe the new seat count, but only when a plan sells a per-seat price. An application with no `config/billing.yml` passes `None` to `anubis::tenancy::router` and has neither behavior.
