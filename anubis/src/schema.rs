//! Diesel schema for the framework-owned core tables.
//!
//! These definitions mirror the SQL migrations shipped in the crate's
//! `migrations/` directory and are kept in sync by hand. Application tables
//! live in the application's own schema module; both sides can join against
//! these tables freely.

diesel::table! {
    /// Registered user accounts. See the auth design in `docs/api.md`.
    users (id) {
        id -> Uuid,
        email -> Text,
        password_hash -> Text,
        created_at -> Timestamptz,
        updated_at -> Timestamptz,
        email_verified_at -> Nullable<Timestamptz>,
        first_name -> Nullable<Text>,
        last_name -> Nullable<Text>,
        time_zone -> Text,
        locale -> Text,
        platform_roles -> Array<Text>,
        password_change_required -> Bool,
        session_generation -> Int8,
        accepted_legal_versions -> Jsonb,
    }
}

diesel::table! {
    /// Invitations an operator sent to open an account on the deployment.
    /// Rows hold a hash of the emailed token, never the token.
    platform_invitations (id) {
        id -> Uuid,
        email -> Text,
        platform_role -> Nullable<Text>,
        invited_by -> Nullable<Uuid>,
        invited_by_name -> Text,
        token_hash -> Text,
        created_at -> Timestamptz,
        sent_at -> Timestamptz,
        expires_at -> Timestamptz,
        accepted_at -> Nullable<Timestamptz>,
        user_id -> Nullable<Uuid>,
        revoked_at -> Nullable<Timestamptz>,
    }
}

diesel::table! {
    /// Single-use tokens for email verification and password reset.
    /// Rows hold a hash of the token, never the token.
    user_tokens (id) {
        id -> Uuid,
        user_id -> Uuid,
        purpose -> Text,
        token_hash -> Text,
        created_at -> Timestamptz,
        expires_at -> Timestamptz,
        payload -> Nullable<Text>,
        attempts -> Int4,
    }
}

diesel::table! {
    /// Browser sessions. Rows hold a hash of the session token, never the token.
    sessions (id) {
        id -> Uuid,
        user_id -> Uuid,
        token_hash -> Text,
        created_at -> Timestamptz,
        expires_at -> Timestamptz,
        generation -> Int8,
    }
}

diesel::table! {
    /// Top-level tenants. Every team belongs to exactly one organization.
    ///
    /// `stripe_customer_id` is null until the organization's first checkout
    /// creates a customer. It is deliberately absent from
    /// [`crate::tenancy::Organization`], which is serialized to members: the
    /// column belongs to [`crate::billing`] and is read there.
    organizations (id) {
        id -> Uuid,
        name -> Text,
        created_at -> Timestamptz,
        updated_at -> Timestamptz,
        stripe_customer_id -> Nullable<Text>,
        /// The `roles.yml` keys this organization has been offered, so a
        /// recommended role it deleted never comes back.
        offered_role_keys -> Array<Text>,
    }
}

diesel::table! {
    /// The tier between an organization and its teams: owns the work, its own
    /// membership, and its own teams. Every organization has at least one.
    sub_tenants (id) {
        id -> Uuid,
        organization_id -> Uuid,
        name -> Text,
        created_at -> Timestamptz,
        updated_at -> Timestamptz,
    }
}

diesel::table! {
    /// Joins users to sub-tenants. A row is the explicit grant a guest
    /// organization member reaches a sub-tenant through, and what sub-tenant
    /// role grants hang off; `suspended_at` makes the row a deny instead.
    sub_tenant_memberships (id) {
        id -> Uuid,
        sub_tenant_id -> Uuid,
        user_id -> Uuid,
        suspended_at -> Nullable<Timestamptz>,
        created_at -> Timestamptz,
        updated_at -> Timestamptz,
    }
}

diesel::table! {
    /// Working tenants. Domain resources chain ownership back to a team, apart
    /// from the records an organization owns directly and shares through
    /// `resource_grants`.
    ///
    /// `sub_tenant_id` is null for an organization-level team, which every
    /// sub-tenant inherits; a set value scopes the team to one sub-tenant.
    teams (id) {
        id -> Uuid,
        organization_id -> Uuid,
        name -> Text,
        created_at -> Timestamptz,
        updated_at -> Timestamptz,
        sub_tenant_id -> Nullable<Uuid>,
    }
}

diesel::table! {
    /// Joins users to organizations; organization-wide role grants hang off it.
    ///
    /// `access` says whether the membership cascades into every sub-tenant
    /// (`full`) or reaches only the ones granted explicitly (`guest`), and
    /// `suspended_at` cuts the member out of the organization entirely.
    organization_memberships (id) {
        id -> Uuid,
        organization_id -> Uuid,
        user_id -> Uuid,
        created_at -> Timestamptz,
        updated_at -> Timestamptz,
        access -> Text,
        suspended_at -> Nullable<Timestamptz>,
    }
}

diesel::table! {
    /// Joins users to teams; team and record role grants hang off it.
    /// `user_id` is null for invited people who have not claimed it yet.
    team_memberships (id) {
        id -> Uuid,
        team_id -> Uuid,
        user_id -> Nullable<Uuid>,
        created_at -> Timestamptz,
        updated_at -> Timestamptz,
    }
}

diesel::table! {
    /// Pending invitations to a team or an organization. Rows hold a hash of
    /// the invitation token, never the token.
    invitations (id) {
        id -> Uuid,
        email -> Text,
        organization_id -> Uuid,
        team_id -> Nullable<Uuid>,
        team_membership_id -> Nullable<Uuid>,
        invited_by -> Nullable<Uuid>,
        token_hash -> Text,
        created_at -> Timestamptz,
        expires_at -> Timestamptz,
    }
}

diesel::table! {
    /// Per-team API credentials ("Developers" section). Tokens live in
    /// `platform_tokens`; this row is the named application.
    platform_applications (id) {
        id -> Uuid,
        team_id -> Uuid,
        name -> Text,
        created_at -> Timestamptz,
        updated_at -> Timestamptz,
    }
}

diesel::table! {
    /// Bearer tokens for platform applications. Rows hold a hash of the
    /// token, never the token.
    platform_tokens (id) {
        id -> Uuid,
        platform_application_id -> Uuid,
        token_hash -> Text,
        created_at -> Timestamptz,
        expires_at -> Nullable<Timestamptz>,
    }
}

diesel::table! {
    /// Optimized avatar images, one per user, served at
    /// `/users/{user_id}/avatar`.
    user_avatars (user_id) {
        user_id -> Uuid,
        image -> Bytea,
        content_type -> Text,
        etag -> Text,
        updated_at -> Timestamptz,
    }
}

diesel::table! {
    /// TOTP enrollment, one per user. Only confirmed rows gate login.
    user_mfa (user_id) {
        user_id -> Uuid,
        totp_secret -> Text,
        confirmed_at -> Nullable<Timestamptz>,
        created_at -> Timestamptz,
        last_used_step -> Nullable<Int8>,
    }
}

diesel::table! {
    /// Single-use MFA recovery codes. Rows hold a hash of the code.
    user_recovery_codes (id) {
        id -> Uuid,
        user_id -> Uuid,
        code_hash -> Text,
        used_at -> Nullable<Timestamptz>,
        created_at -> Timestamptz,
    }
}

diesel::table! {
    /// Registered passkeys (WebAuthn credentials), any number per user.
    user_passkeys (id) {
        id -> Uuid,
        user_id -> Uuid,
        name -> Text,
        credential -> Jsonb,
        created_at -> Timestamptz,
        last_used_at -> Nullable<Timestamptz>,
    }
}

diesel::table! {
    /// In-flight WebAuthn ceremonies. Rows hold a hash of the state token.
    webauthn_states (id) {
        id -> Uuid,
        purpose -> Text,
        user_id -> Nullable<Uuid>,
        token_hash -> Text,
        state -> Jsonb,
        created_at -> Timestamptz,
        expires_at -> Timestamptz,
    }
}

diesel::table! {
    /// Links a user account to its subject at an OpenID Connect provider.
    oauth_identities (id) {
        id -> Uuid,
        user_id -> Uuid,
        provider -> Text,
        subject -> Text,
        email -> Nullable<Text>,
        created_at -> Timestamptz,
        updated_at -> Timestamptz,
    }
}

diesel::table! {
    /// In-flight authorization-code flows. Rows hold a hash of the state token.
    oauth_states (id) {
        id -> Uuid,
        provider -> Text,
        token_hash -> Text,
        nonce -> Text,
        pkce_verifier -> Text,
        destination -> Nullable<Text>,
        created_at -> Timestamptz,
        expires_at -> Timestamptz,
    }
}

diesel::table! {
    /// Background work waiting to run. See the queue design in `docs/jobs.md`.
    jobs (id) {
        id -> Uuid,
        queue -> Text,
        kind -> Text,
        payload -> Jsonb,
        attempts -> Int4,
        max_attempts -> Int4,
        run_at -> Timestamptz,
        locked_at -> Nullable<Timestamptz>,
        locked_by -> Nullable<Text>,
        last_error -> Nullable<Text>,
        created_at -> Timestamptz,
        updated_at -> Timestamptz,
    }
}

diesel::table! {
    /// Jobs that exhausted their attempts, kept for operators to inspect.
    dead_jobs (id) {
        id -> Uuid,
        queue -> Text,
        kind -> Text,
        payload -> Jsonb,
        attempts -> Int4,
        last_error -> Nullable<Text>,
        enqueued_at -> Timestamptz,
        failed_at -> Timestamptz,
    }
}

diesel::table! {
    /// Team-owned outgoing webhook subscriptions. See `docs/webhooks.md`.
    ///
    /// `secret` holds the credential a delivery needs, sealed with
    /// [`crate::auth::secret_box`] rather than hashed: the signing secret of
    /// a `json` endpoint, or the whole address of a `discord` or `slack` one.
    webhook_endpoints (id) {
        id -> Uuid,
        team_id -> Uuid,
        url -> Text,
        description -> Nullable<Text>,
        event_types -> Array<Text>,
        active -> Bool,
        secret -> Text,
        created_at -> Timestamptz,
        updated_at -> Timestamptz,
        format -> Text,
        resource_kind -> Nullable<Text>,
        resource_id -> Nullable<Uuid>,
    }
}

diesel::table! {
    /// One event's delivery to one endpoint, with its attempt history.
    webhook_deliveries (id) {
        id -> Uuid,
        webhook_endpoint_id -> Uuid,
        event_type -> Text,
        payload -> Jsonb,
        status -> Text,
        attempts -> Int4,
        response_status -> Nullable<Int4>,
        last_error -> Nullable<Text>,
        delivered_at -> Nullable<Timestamptz>,
        created_at -> Timestamptz,
        updated_at -> Timestamptz,
    }
}

diesel::table! {
    /// An organization's subscription, mirroring Stripe's. See `docs/billing.md`.
    ///
    /// The free plan is the absence of a plan subscription, which is the one
    /// whose `subject_type` is null; `plan_key` names a plan in
    /// `config/billing.yml` rather than a row in another table. A subscription
    /// with a subject pays for one of the application's records and buys no
    /// plan.
    subscriptions (id) {
        id -> Uuid,
        organization_id -> Uuid,
        plan_key -> Nullable<Text>,
        stripe_subscription_id -> Text,
        status -> Text,
        billing_interval -> Text,
        quantity -> Int4,
        current_period_end -> Nullable<Timestamptz>,
        cancel_at_period_end -> Bool,
        created_at -> Timestamptz,
        updated_at -> Timestamptz,
        stripe_event_at -> Nullable<Timestamptz>,
        subject_type -> Nullable<Text>,
        subject_id -> Nullable<Uuid>,
    }
}

diesel::table! {
    /// A subscription's line items, one per Stripe price. See `docs/billing.md`.
    ///
    /// Written only beside their subscription, in the same guarded write, so
    /// they are exactly as current as the row they belong to.
    subscription_items (id) {
        id -> Uuid,
        subscription_id -> Uuid,
        stripe_item_id -> Text,
        stripe_price_id -> Text,
        quantity -> Nullable<Int4>,
        created_at -> Timestamptz,
        updated_at -> Timestamptz,
    }
}

diesel::table! {
    /// One prepaid credit balance per organization, with its auto-recharge
    /// settings and the recharge in flight. See `docs/billing.md`.
    ///
    /// `balance_micros` is the sum of the organization's `wallet_entries`,
    /// moved in the same transaction as each entry under this row's lock.
    wallets (organization_id) {
        organization_id -> Uuid,
        currency -> Text,
        balance_micros -> Int8,
        auto_recharge_threshold_micros -> Nullable<Int8>,
        auto_recharge_amount_micros -> Nullable<Int8>,
        recharge_payment_method_id -> Nullable<Text>,
        recharge_payment_method_saved_at -> Nullable<Timestamptz>,
        recharge_attempt_id -> Nullable<Uuid>,
        recharge_attempt_amount_micros -> Nullable<Int8>,
        recharge_attempt_revision -> Int4,
        recharge_armed_at -> Nullable<Timestamptz>,
        recharge_queued_at -> Nullable<Timestamptz>,
        recharge_charge_started_at -> Nullable<Timestamptz>,
        recharge_failed_at -> Nullable<Timestamptz>,
        recharge_failure -> Nullable<Text>,
        created_at -> Timestamptz,
        updated_at -> Timestamptz,
    }
}

diesel::table! {
    /// The wallet's append-only ledger: credits positive, debits negative.
    ///
    /// Nothing updates or deletes a row. `position` orders one organization's
    /// entries as their balances chain. See `docs/billing.md`.
    wallet_entries (id) {
        id -> Uuid,
        organization_id -> Uuid,
        position -> Int8,
        kind -> Text,
        amount_micros -> Int8,
        balance_after_micros -> Int8,
        requested_micros -> Nullable<Int8>,
        idempotency_key -> Text,
        stripe_payment_intent_id -> Nullable<Text>,
        description -> Nullable<Text>,
        subject_type -> Nullable<Text>,
        subject_id -> Nullable<Uuid>,
        created_at -> Timestamptz,
    }
}

diesel::table! {
    /// Subscription events received from Stripe. See `docs/billing.md`.
    ///
    /// Written the moment a signed request arrives and never rewritten, only
    /// stamped: `processed_at` when its job succeeds, `error` when it fails.
    stripe_billing_events (id) {
        id -> Uuid,
        stripe_event_id -> Text,
        event_type -> Text,
        payload -> Jsonb,
        stripe_created_at -> Nullable<Timestamptz>,
        received_at -> Timestamptz,
        processed_at -> Nullable<Timestamptz>,
        error -> Nullable<Text>,
        updated_at -> Timestamptz,
    }
}

diesel::table! {
    /// One person's in-app notifications. See `docs/notifications.md`.
    ///
    /// `kind` is the machine-readable type an application translates by;
    /// `title`, `body`, and `href` are the rendered notice, stored once so the
    /// inbox reads as it was written.
    notifications (id) {
        id -> Uuid,
        user_id -> Uuid,
        team_id -> Nullable<Uuid>,
        kind -> Text,
        title -> Text,
        body -> Nullable<Text>,
        href -> Nullable<Text>,
        read_at -> Nullable<Timestamptz>,
        created_at -> Timestamptz,
    }
}

diesel::table! {
    /// One row per legal document version a person accepted. See
    /// `docs/legal.md`.
    ///
    /// Append-only. `user_id` is null once the account is deleted, which is
    /// what the copied `email` survives; `accepted_at` is the browser's clock
    /// and `created_at` the database's.
    legal_document_acceptances (id) {
        id -> Uuid,
        user_id -> Nullable<Uuid>,
        email -> Text,
        document -> Text,
        document_version -> Timestamptz,
        source -> Text,
        accepted_at -> Timestamptz,
        ip_address -> Nullable<Text>,
        user_agent -> Nullable<Text>,
        created_at -> Timestamptz,
    }
}

diesel::table! {
    /// One row per cookie consent decision tied to an account. See
    /// `docs/legal.md`.
    ///
    /// Append-only, kept like `legal_document_acceptances`. `categories` is one boolean
    /// per category `config/legal.yml` lists.
    cookie_consents (id) {
        id -> Uuid,
        user_id -> Nullable<Uuid>,
        email -> Text,
        decision -> Text,
        categories -> Jsonb,
        policy_version -> Timestamptz,
        decided_at -> Timestamptz,
        ip_address -> Nullable<Text>,
        user_agent -> Nullable<Text>,
        created_at -> Timestamptz,
    }
}

diesel::table! {
    /// The append-only audit log. See `docs/audit.md`.
    ///
    /// `team_id` is null for an account event, which belongs to the person
    /// rather than to a tenant; `user_id` is null for a system act and for an
    /// actor whose account has since been deleted, which is what `actor_name`
    /// survives. Nothing updates or deletes a row, so there is no
    /// `updated_at`.
    audit_events (id) {
        id -> Uuid,
        team_id -> Nullable<Uuid>,
        organization_id -> Nullable<Uuid>,
        user_id -> Nullable<Uuid>,
        actor_name -> Nullable<Text>,
        action -> Text,
        subject_type -> Text,
        subject_id -> Nullable<Uuid>,
        subject_label -> Nullable<Text>,
        changes -> Jsonb,
        request_id -> Nullable<Text>,
        created_at -> Timestamptz,
        ip_address -> Nullable<Text>,
        user_agent -> Nullable<Text>,
        reported_location -> Nullable<Text>,
        connected_client -> Nullable<Text>,
    }
}

diesel::table! {
    /// One row per distinct fault the application noticed in itself, and the
    /// issue it was filed as. Keyed by fingerprint, so an error in a loop is
    /// one row counting occurrences rather than one row each. See
    /// `anubis::reporting`.
    error_reports (fingerprint) {
        fingerprint -> Text,
        source -> Text,
        kind -> Text,
        title -> Text,
        sample -> Jsonb,
        state -> Text,
        issue_number -> Nullable<Int8>,
        issue_url -> Nullable<Text>,
        occurrences -> Int8,
        reported_occurrences -> Int8,
        failure -> Nullable<Text>,
        create_unconfirmed -> Bool,
        first_seen_at -> Timestamptz,
        last_seen_at -> Timestamptz,
        checked_at -> Timestamptz,
        filed_at -> Nullable<Timestamptz>,
    }
}

diesel::table! {
    /// Feedback and bug reports people write, each filed as an issue of its
    /// own. See `anubis::reporting::user_reports`.
    user_reports (id) {
        id -> Uuid,
        kind -> Text,
        message -> Text,
        page -> Nullable<Text>,
        build -> Nullable<Text>,
        browser -> Nullable<Text>,
        user_id -> Nullable<Uuid>,
        reply_email -> Nullable<Text>,
        state -> Text,
        issue_number -> Nullable<Int8>,
        issue_url -> Nullable<Text>,
        failure -> Nullable<Text>,
        create_unconfirmed -> Bool,
        created_at -> Timestamptz,
        filed_at -> Nullable<Timestamptz>,
    }
}

diesel::joinable!(sessions -> users (user_id));
diesel::joinable!(user_reports -> users (user_id));
diesel::joinable!(user_avatars -> users (user_id));
diesel::joinable!(user_mfa -> users (user_id));
diesel::joinable!(user_recovery_codes -> users (user_id));
diesel::joinable!(user_passkeys -> users (user_id));
diesel::joinable!(oauth_identities -> users (user_id));
diesel::joinable!(platform_applications -> teams (team_id));
diesel::joinable!(platform_tokens -> platform_applications (platform_application_id));
diesel::joinable!(invitations -> organizations (organization_id));
diesel::joinable!(invitations -> teams (team_id));
diesel::joinable!(user_tokens -> users (user_id));
diesel::joinable!(teams -> organizations (organization_id));
diesel::joinable!(sub_tenants -> organizations (organization_id));
diesel::joinable!(sub_tenant_memberships -> sub_tenants (sub_tenant_id));
diesel::joinable!(sub_tenant_memberships -> users (user_id));
diesel::joinable!(organization_memberships -> organizations (organization_id));
diesel::joinable!(organization_memberships -> users (user_id));
diesel::joinable!(team_memberships -> teams (team_id));
diesel::joinable!(team_memberships -> users (user_id));
diesel::table! {
    /// An organization's roles: named, coloured, ordered bundles of
    /// permission keys. A row seeded from `roles.yml` carries its `key`, and
    /// each of `name`, `color`, and `permissions` follows that key's
    /// definition while null.
    roles (id) {
        id -> Uuid,
        organization_id -> Uuid,
        key -> Nullable<Text>,
        name -> Nullable<Text>,
        color -> Nullable<Text>,
        position -> Int4,
        permissions -> Nullable<Array<Text>>,
        created_at -> Timestamptz,
        updated_at -> Timestamptz,
    }
}

diesel::table! {
    /// One role granted through one membership, which is the grant's scope:
    /// the organization, a sub-tenant, a team, or one record of a team.
    /// `scope_type` and `scope_id` are generated from the holder.
    role_grants (id) {
        id -> Uuid,
        organization_id -> Uuid,
        role_id -> Uuid,
        organization_membership_id -> Nullable<Uuid>,
        sub_tenant_id -> Nullable<Uuid>,
        sub_tenant_membership_id -> Nullable<Uuid>,
        team_id -> Nullable<Uuid>,
        team_membership_id -> Nullable<Uuid>,
        resource_id -> Nullable<Uuid>,
        granted_by -> Nullable<Uuid>,
        created_at -> Timestamptz,
        scope_type -> Text,
        scope_id -> Uuid,
    }
}

diesel::table! {
    /// The roles an organization invitation offers, granted when it is claimed.
    invitation_roles (invitation_id, role_id) {
        invitation_id -> Uuid,
        role_id -> Uuid,
        organization_id -> Uuid,
    }
}

diesel::table! {
    /// A team's reach into the records its organization owns directly: every
    /// record of one kind (`resource_id` null), or one record of it.
    resource_grants (id) {
        id -> Uuid,
        organization_id -> Uuid,
        team_id -> Uuid,
        kind -> Text,
        resource_id -> Nullable<Uuid>,
        granted_by -> Nullable<Uuid>,
        created_at -> Timestamptz,
    }
}

diesel::allow_tables_to_appear_in_same_query!(sessions, users);
diesel::allow_tables_to_appear_in_same_query!(oauth_identities, users);
diesel::allow_tables_to_appear_in_same_query!(user_tokens, users);
diesel::allow_tables_to_appear_in_same_query!(
    organizations,
    sub_tenants,
    teams,
    organization_memberships,
    sub_tenant_memberships,
    team_memberships,
    invitations,
    users,
    roles,
    role_grants,
    invitation_roles,
    resource_grants,
);
diesel::joinable!(roles -> organizations (organization_id));
diesel::joinable!(resource_grants -> teams (team_id));
diesel::joinable!(role_grants -> roles (role_id));
diesel::joinable!(invitation_roles -> roles (role_id));
diesel::joinable!(invitation_roles -> invitations (invitation_id));
diesel::joinable!(subscriptions -> organizations (organization_id));
diesel::allow_tables_to_appear_in_same_query!(subscriptions, organizations);
diesel::joinable!(subscription_items -> subscriptions (subscription_id));
diesel::allow_tables_to_appear_in_same_query!(subscription_items, subscriptions);
diesel::joinable!(wallets -> organizations (organization_id));
diesel::joinable!(wallet_entries -> wallets (organization_id));
diesel::allow_tables_to_appear_in_same_query!(wallet_entries, wallets);
diesel::joinable!(webhook_endpoints -> teams (team_id));
diesel::joinable!(webhook_deliveries -> webhook_endpoints (webhook_endpoint_id));
diesel::allow_tables_to_appear_in_same_query!(platform_applications, platform_tokens, teams);
diesel::allow_tables_to_appear_in_same_query!(webhook_endpoints, webhook_deliveries, teams);
diesel::joinable!(notifications -> users (user_id));
diesel::joinable!(notifications -> teams (team_id));
// The audit log is read on its own, filtered by the tenant and the actor it
// already carries, so it declares its foreign keys without joining across
// them. Adding it to an existing `allow_tables_to_appear_in_same_query!` group
// would re-declare pairs that group already covers.
diesel::joinable!(audit_events -> teams (team_id));
diesel::joinable!(audit_events -> organizations (organization_id));
diesel::joinable!(audit_events -> users (user_id));
// The legal records are written and read on their own, by the person they
// name, so they declare their key without joining across it.
diesel::joinable!(legal_document_acceptances -> users (user_id));
diesel::joinable!(cookie_consents -> users (user_id));

diesel::table! {
    /// Third-party clients of the authorization server, fetched from a Client
    /// ID Metadata Document or registered dynamically. See
    /// `docs/oauth-server.md`.
    oauth_clients (id) {
        id -> Uuid,
        client_id -> Text,
        kind -> Text,
        name -> Text,
        client_uri -> Nullable<Text>,
        redirect_uris -> Array<Text>,
        created_at -> Timestamptz,
        refresh_after -> Nullable<Timestamptz>,
        grant_types -> Array<Text>,
    }
}

diesel::table! {
    /// Authorization requests waiting on the person's consent, delivered to a
    /// redirect URI or, for the device grant, to a device that polls.
    oauth_authorization_requests (id) {
        id -> Uuid,
        client_id -> Uuid,
        redirect_uri -> Nullable<Text>,
        scopes -> Array<Text>,
        state -> Nullable<Text>,
        code_challenge -> Nullable<Text>,
        resource -> Text,
        created_at -> Timestamptz,
        expires_at -> Timestamptz,
        device_code_id -> Nullable<Uuid>,
        entered_by -> Nullable<Uuid>,
    }
}

diesel::table! {
    /// One person's consent for one client; every token descends from one.
    oauth_grants (id) {
        id -> Uuid,
        user_id -> Uuid,
        client_id -> Uuid,
        scopes -> Array<Text>,
        resource -> Text,
        created_at -> Timestamptz,
        last_used_at -> Timestamptz,
        revoked_at -> Nullable<Timestamptz>,
    }
}

diesel::table! {
    /// Single-use authorization codes. Rows hold a hash of the code.
    oauth_authorization_codes (id) {
        id -> Uuid,
        grant_id -> Uuid,
        code_hash -> Text,
        redirect_uri -> Text,
        code_challenge -> Text,
        expires_at -> Timestamptz,
        used_at -> Nullable<Timestamptz>,
    }
}

diesel::table! {
    /// Rotating refresh tokens. Rows hold a hash of the token.
    oauth_refresh_tokens (id) {
        id -> Uuid,
        grant_id -> Uuid,
        token_hash -> Text,
        created_at -> Timestamptz,
        expires_at -> Timestamptz,
        used_at -> Nullable<Timestamptz>,
    }
}

diesel::table! {
    /// Short-lived bearer access tokens. Rows hold a hash of the token.
    oauth_access_tokens (id) {
        id -> Uuid,
        grant_id -> Uuid,
        token_hash -> Text,
        scopes -> Array<Text>,
        created_at -> Timestamptz,
        expires_at -> Timestamptz,
    }
}

diesel::table! {
    /// Device authorizations (RFC 8628). Rows hold hashes of both codes.
    oauth_device_codes (id) {
        id -> Uuid,
        client_id -> Uuid,
        device_code_hash -> Text,
        user_code_hash -> Text,
        interval_seconds -> Int4,
        last_polled_at -> Nullable<Timestamptz>,
        created_at -> Timestamptz,
        expires_at -> Timestamptz,
        grant_id -> Nullable<Uuid>,
        denied_at -> Nullable<Timestamptz>,
        used_at -> Nullable<Timestamptz>,
    }
}

diesel::table! {
    /// Long-running MCP tool calls a connected client polls (the Tasks
    /// extension), bound to the grant whose token started them. See
    /// `anubis::mcp::tasks`.
    mcp_tasks (id) {
        id -> Uuid,
        grant_id -> Uuid,
        tool -> Text,
        status -> Text,
        status_message -> Nullable<Text>,
        result -> Nullable<Jsonb>,
        created_at -> Timestamptz,
        updated_at -> Timestamptz,
        expires_at -> Timestamptz,
    }
}

diesel::table! {
    /// The deployment's credentials and settings, one row per name. A secret
    /// is sealed with [`crate::auth::secret_box`] in `sealed_value`; a
    /// setting that is not secret is stored as written in `plain_value`. See
    /// `anubis::credentials`.
    credentials (id) {
        id -> Uuid,
        name -> Text,
        sealed_value -> Nullable<Text>,
        plain_value -> Nullable<Text>,
        expires_at -> Nullable<Timestamptz>,
        expiry_source -> Nullable<Text>,
        warned_days_before_expiry -> Nullable<Int4>,
        checked_at -> Nullable<Timestamptz>,
        verified_at -> Nullable<Timestamptz>,
        refused_at -> Nullable<Timestamptz>,
        refusal -> Nullable<Text>,
        refused_in_use -> Bool,
        value_set_at -> Nullable<Timestamptz>,
        value_set_by -> Nullable<Uuid>,
        created_at -> Timestamptz,
        updated_at -> Timestamptz,
    }
}

diesel::table! {
    /// A Slack or Discord channel the deployment posts operator events to.
    /// The address is a credential, sealed in `credentials` as
    /// `STAFF_CHANNEL_<id>`; this row keeps the form it is shown in. See
    /// `anubis::staff_channels`.
    staff_channels (id) {
        id -> Uuid,
        name -> Text,
        kind -> Text,
        shown_address -> Text,
        event_types -> Array<Text>,
        active -> Bool,
        pause_reason -> Nullable<Text>,
        next_send_at -> Nullable<Timestamptz>,
        run_id -> Nullable<Uuid>,
        run_due_at -> Nullable<Timestamptz>,
        created_at -> Timestamptz,
        updated_at -> Timestamptz,
    }
}

diesel::table! {
    /// One event's delivery to one staff channel, and how it went.
    staff_channel_deliveries (id) {
        id -> Uuid,
        staff_channel_id -> Uuid,
        event_type -> Text,
        payload -> Jsonb,
        status -> Text,
        attempts -> Int4,
        response_status -> Nullable<Int4>,
        last_error -> Nullable<Text>,
        sent_at -> Nullable<Timestamptz>,
        created_at -> Timestamptz,
        updated_at -> Timestamptz,
    }
}

diesel::table! {
    /// Every version of the application that has gone live, once each.
    releases (version) {
        version -> Text,
        went_live_at -> Timestamptz,
    }
}

diesel::joinable!(staff_channel_deliveries -> staff_channels (staff_channel_id));

diesel::joinable!(credentials -> users (value_set_by));
diesel::joinable!(mcp_tasks -> oauth_grants (grant_id));
diesel::joinable!(oauth_authorization_requests -> oauth_clients (client_id));
diesel::joinable!(oauth_authorization_requests -> oauth_device_codes (device_code_id));
diesel::joinable!(oauth_device_codes -> oauth_clients (client_id));
diesel::joinable!(oauth_device_codes -> oauth_grants (grant_id));
diesel::joinable!(oauth_grants -> oauth_clients (client_id));
diesel::joinable!(oauth_grants -> users (user_id));
diesel::joinable!(oauth_authorization_codes -> oauth_grants (grant_id));
diesel::joinable!(oauth_refresh_tokens -> oauth_grants (grant_id));
diesel::joinable!(oauth_access_tokens -> oauth_grants (grant_id));
diesel::allow_tables_to_appear_in_same_query!(
    credentials,
    staff_channels,
    staff_channel_deliveries,
    releases,
    oauth_clients,
    oauth_authorization_requests,
    oauth_grants,
    oauth_authorization_codes,
    oauth_refresh_tokens,
    oauth_access_tokens,
    oauth_device_codes,
    mcp_tasks,
    users,
);
