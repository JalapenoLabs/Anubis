//! The audit log: who did what, recorded where the write happened.
//!
//! Bullet Train shipped audit logs as a Pro module; here they are framework
//! plumbing, on the same terms outgoing webhooks are. [`record`] writes one row
//! through the caller's own connection, so an audit event commits with the
//! write that caused it and a rolled-back write leaves nothing behind. Nothing
//! in the framework updates or deletes a row, and no endpoint offers either:
//! the log is append-only, which is the only property that makes it evidence.
//!
//! # Recording
//!
//! A handler picks up the ambient facts with the [`Context`] extractor, names
//! the actor, and hands both to [`record`]:
//!
//! ```ignore
//! async fn rename_team(
//!     member: TeamMember,
//!     context: audit::Context,
//!     Json(body): Json<NameBody>,
//! ) -> Result<impl IntoResponse, ApiError> {
//!     // ... perform the rename ...
//!     audit::record(
//!         &mut connection,
//!         &context.by(&member.user),
//!         &audit::Event::new(audit::TEAM_RENAMED, "Team")
//!             .team(member.team.id)
//!             .subject(member.team.id)
//!             .label(&name)
//!             .changes(Changes::new().field("name", old_name, name.clone())),
//!     )
//!     .await?;
//! }
//! ```
//!
//! # What a row says
//!
//! `action` is the verb. A scaffolded model records the bare lifecycle action
//! (`created`, `updated`, `destroyed`) and names itself in `subject_type`; the
//! framework's own surfaces record a dotted verb, and every one of them is a
//! constant in this module ([`TEAM_RENAMED`], [`MEMBER_ROLE_CHANGED`], and so
//! on).
//!
//! `team_id` and `organization_id` say where the act happened, and at most one
//! of them is set: a team-level act names its team, an organization-level act
//! names its organization, and an account-level act such as a password change
//! names neither, because it happens outside every tenant the account belongs
//! to.
//!
//! `actor_name` and `subject_label` are copied rather than joined. A log that
//! renders "(deleted user)" where a name belongs has lost the answer it exists
//! to give, so the row keeps how both read at the moment they were written.
//!
//! # Secrets
//!
//! [`Changes`] never carries one, and not because anything strips it
//! afterwards. A scaffolded model's change set is computed by
//! [`Changes::between`] from the serialized record, which is the same shape the
//! REST API answers with and so holds nothing secret to begin with; the
//! framework's own credential events record an empty change set, because the
//! fact that a password changed is the whole of what an auditor needs and the
//! password is not.
//!
//! # Reading
//!
//! [`router`] serves the team-scoped listing at
//! `/teams/{team_id}/audit-events`, gated on the admin role, and the caller's
//! own account events at `/audit-events`. Applications mount it under
//! `/account`. See `docs/audit.md`.

mod event;
mod routes;

use diesel::prelude::*;
use diesel_async::{AsyncPgConnection, RunQueryDsl};
use uuid::Uuid;

use crate::schema::audit_events;

#[doc(inline)]
pub use event::{AuditEvent, Changes, Context, Event, person_label};
#[doc(inline)]
pub use routes::router;

/// A team was created inside its organization.
pub const TEAM_CREATED: &str = "team.created";
/// A team was renamed.
pub const TEAM_RENAMED: &str = "team.renamed";
/// A team was dissolved, taking its records with it.
pub const TEAM_DESTROYED: &str = "team.destroyed";
/// An organization was created.
pub const ORGANIZATION_CREATED: &str = "organization.created";
/// An organization was renamed.
pub const ORGANIZATION_RENAMED: &str = "organization.renamed";
/// An organization was deleted, taking its teams with it.
pub const ORGANIZATION_DESTROYED: &str = "organization.destroyed";
/// Somebody joined a tenant by claiming their invitation.
pub const MEMBER_ADDED: &str = "member.added";
/// A member's roles were replaced with a new set.
pub const MEMBER_ROLE_CHANGED: &str = "member.role_changed";
/// An organization made a role of its own.
pub const ROLE_CREATED: &str = "role.created";
/// A role's name, colour, or permissions changed.
pub const ROLE_UPDATED: &str = "role.updated";
/// A role was deleted, and everybody holding it lost it.
pub const ROLE_DESTROYED: &str = "role.destroyed";
/// An organization's roles were put in a new order.
pub const ROLE_REORDERED: &str = "role.reordered";
/// What a team reaches of one kind of the organization's own records changed.
pub const TEAM_ACCESS_CHANGED: &str = "team.access_changed";
/// Somebody removed somebody else from a tenant.
pub const MEMBER_REMOVED: &str = "member.removed";
/// Somebody left a tenant of their own accord.
pub const MEMBER_LEFT: &str = "member.left";
/// An invitation was sent.
///
/// Recorded for a tenant invitation and, on the subject type
/// `PlatformInvitation`, for an operator's invitation to the deployment.
pub const INVITATION_CREATED: &str = "invitation.created";
/// A pending invitation went out again with a fresh link, replacing the old.
pub const INVITATION_RESENT: &str = "invitation.resent";
/// An invitation was accepted: the member joined, or the account was created.
pub const INVITATION_CLAIMED: &str = "invitation.claimed";
/// A pending invitation was taken back before it was claimed.
pub const INVITATION_REVOKED: &str = "invitation.revoked";
/// An account's password was rotated.
pub const PASSWORD_CHANGED: &str = "password.changed";
/// An operator gave an account a temporary password it must replace.
///
/// The change set is empty: who did it to whom is the record, and the
/// password itself is never written anywhere.
pub const PASSWORD_TEMPORARY_SET: &str = "password.temporary_set";
/// An account confirmed a TOTP enrollment.
pub const MFA_ENROLLED: &str = "mfa.enrolled";
/// An account turned its TOTP second factor off.
pub const MFA_DISABLED: &str = "mfa.disabled";
/// An account registered a passkey.
pub const PASSKEY_ADDED: &str = "passkey.added";
/// An account removed one of its passkeys.
pub const PASSKEY_REMOVED: &str = "passkey.removed";
/// An account signed one of its own sessions out.
pub const SESSION_REVOKED: &str = "session.revoked";
/// An account was deleted, along with the tenancy it left behind.
pub const ACCOUNT_DELETED: &str = "account.deleted";
/// An account stored a new profile picture.
///
/// The change set carries one field, `version`, from the picture it replaced
/// (null when there was none) to the one now served: the same token profile
/// payloads carry as `avatar_version`. Never the image.
pub const AVATAR_UPLOADED: &str = "avatar.uploaded";
/// An account removed its profile picture.
///
/// The change set carries `version` from the picture removed to null.
pub const AVATAR_REMOVED: &str = "avatar.removed";
/// An application's image screen refused a profile picture, so nothing was
/// stored.
///
/// The change set is empty. The record is that a refusal happened and to whom;
/// the image is never kept, and why the screen refused it is the
/// application's to log, never the framework's. See [`crate::images`].
pub const AVATAR_REFUSED: &str = "avatar.refused";
/// An account signed in, by any path, and a browser session began.
///
/// Recorded by every path that issues a session: registering, a password, a
/// password and a second factor, an emailed code, a passkey, and an OpenID
/// Connect provider. The change set carries one field, `method`, naming which
/// of [`crate::auth::SignInMethod`] it was. A session is created rather than
/// edited, and a create otherwise records an empty set; the method is the one
/// fact the new session was created with that a reader needs, so it is written
/// as the field that moved from nothing to that value.
pub const SESSION_CREATED: &str = "session.created";
/// An account accepted a version of a legal document.
///
/// Recorded once per document, with the registration that created the account
/// or from the acceptance modal. The label is the document's title, and the
/// change set carries one field, `version`, from the version accepted before
/// (null for the first) to the one accepted now. The evidence itself is the
/// `legal_document_acceptances` row written beside it; see `docs/legal.md`.
pub const LEGAL_DOCUMENT_ACCEPTED: &str = "legal_document.accepted";
/// A person approved a client on the consent screen, creating a grant.
///
/// Recorded alike for a client that was redirected to the screen and for a
/// device whose user code the person entered. The subject is the grant,
/// labeled with the client's name, and the change set carries the scopes
/// approved. See `docs/oauth-server.md`.
pub const OAUTH_GRANTED: &str = "oauth.granted";
/// A grant ended: the person revoked the connection, or the client revoked its
/// own refresh token.
pub const OAUTH_REVOKED: &str = "oauth.revoked";
/// A spent authorization code was presented again, so its grant was revoked.
///
/// Two parties holding one code is how an intercepted code looks, which is why
/// OAuth 2.1 has the grant revoked rather than the second exchange merely
/// refused.
pub const OAUTH_CODE_REUSED: &str = "oauth.code_reused";
/// A rotated-away refresh token was presented again, so its grant was revoked.
///
/// The refresh-token family is the grant, and a token used twice means it was
/// copied; ending the family is what makes a stolen refresh token worth one
/// race at most.
pub const OAUTH_REFRESH_REUSED: &str = "oauth.refresh_reused";
/// An application changed a subscription's line items through
/// `billing::Subscriptions`: an add-on added or removed, a quantity moved.
///
/// Recorded on the organization; the subject is the subscription, labeled with
/// the record it pays for, and the change set carries the items before and
/// after as `{price, quantity}` pairs. See `docs/billing.md`.
pub const SUBSCRIPTION_ITEMS_CHANGED: &str = "subscription.items_changed";
/// An application cancelled a subscription through `billing::Subscriptions`.
///
/// The change set says which way: `cancel_at_period_end` moving to `true`, or
/// `status` moving to `canceled` for a cancellation that took effect at once.
pub const SUBSCRIPTION_CANCELED: &str = "subscription.canceled";
/// A payment through Stripe Checkout credited an organization's wallet.
///
/// Recorded on the organization, attributed to the system (a Stripe event did
/// it); the subject is the ledger entry, and the change set is `balance`
/// before and after. See `docs/billing.md`.
pub const WALLET_TOPPED_UP: &str = "wallet.topped_up";
/// An auto-recharge charged the saved card and credited the wallet.
pub const WALLET_RECHARGED: &str = "wallet.recharged";
/// Stripe refunded a payment that bought credit, and the wallet was debited.
pub const WALLET_REFUNDED: &str = "wallet.refunded";
/// A refund failed or was cancelled after it was debited, so the credit came back.
pub const WALLET_REFUND_REVERSED: &str = "wallet.refund_reversed";
/// A person turned auto-recharge on, changed it, or turned it off.
///
/// The change set is `threshold_micros` and `amount_micros`, null when off.
pub const WALLET_AUTO_RECHARGE_CHANGED: &str = "wallet.auto_recharge_changed";
/// A recharge was refused at Stripe, so auto-recharge was turned off.
pub const WALLET_AUTO_RECHARGE_FAILED: &str = "wallet.auto_recharge_failed";
/// A value was stored under a credential's name where there was none, by an
/// operator or, from the environment, by the system. See [`crate::credentials`].
pub const CREDENTIAL_SET: &str = "credential.set";
/// A credential's value was replaced by another.
pub const CREDENTIAL_REPLACED: &str = "credential.replaced";
/// Only a credential's expiry moved; the change set is `expires_at`.
pub const CREDENTIAL_EXPIRY_CHANGED: &str = "credential.expiry_changed";
/// A credential's value was cleared.
pub const CREDENTIAL_CLEARED: &str = "credential.cleared";
/// An operator added a staff channel; the subject is `Platform::StaffChannel`,
/// labelled with its name, at the platform tier. See [`crate::staff_channels`].
pub const STAFF_CHANNEL_CREATED: &str = "staff_channel.created";
/// An operator renamed a staff channel, changed its events or its address, or
/// paused or resumed it. The address appears only as it is shown, its token
/// hidden.
pub const STAFF_CHANNEL_UPDATED: &str = "staff_channel.updated";
/// An operator removed a staff channel, its delivery log with it.
pub const STAFF_CHANNEL_DESTROYED: &str = "staff_channel.destroyed";
/// The framework paused a staff channel whose service refused its address or
/// which kept failing, attributed to the system; the change set is `active`.
pub const STAFF_CHANNEL_PAUSED: &str = "staff_channel.paused";
/// A device code was presented again after it was exchanged, so its grant was
/// revoked.
///
/// The device code is the program's credential for the device grant (RFC 8628)
/// and is exchanged once. Presented a second time, it is either held by a
/// second party or retried by a program whose first answer was lost, which
/// the server cannot tell apart, so both are treated exactly as a replayed
/// authorization code is.
pub const OAUTH_DEVICE_CODE_REUSED: &str = "oauth.device_code_reused";

/// Writes one audit event through `connection`, returning its id.
///
/// `context` says who acted and in which request; `event` says what happened.
/// Both are borrowed, because a handler recording two events in one request
/// reuses the same context.
///
/// The insert rides the caller's own connection, which is the point: recording
/// inside the transaction that performed the write means a rolled-back write
/// records nothing, and a committed write never loses its evidence. See
/// `docs/jobs.md` for the same argument about the job queue.
///
/// # Errors
/// Returns the underlying query error when the insert fails. Returning a query
/// error is deliberate: the caller is already inside a Diesel transaction, so
/// the failure joins the rollback of the write it belongs to rather than
/// needing an error type of its own.
///
/// # Examples
/// ```ignore
/// connection
///     .transaction::<_, diesel::result::Error, _>(async |connection| {
///         let record = insert_project(connection).await?;
///         anubis::audit::record(
///             connection,
///             &context,
///             &anubis::audit::Event::created("Project", record.id)
///                 .team(team_id)
///                 .label(&record.name),
///         )
///         .await?;
///         Ok(record)
///     })
///     .await?;
/// ```
pub async fn record(
    connection: &mut AsyncPgConnection,
    context: &Context,
    event: &Event<'_>,
) -> QueryResult<Uuid> {
    diesel::insert_into(audit_events::table)
        .values(event::NewAuditEvent {
            team_id: event.team_id(),
            organization_id: event.organization_id(),
            user_id: context.actor_id(),
            actor_name: context.actor_name(),
            action: event.action(),
            subject_type: event.subject_type(),
            subject_id: event.subject_id(),
            subject_label: event.subject_label(),
            changes: event.change_set().as_value(),
            request_id: context.request_id(),
            ip_address: context
                .origin()
                .and_then(|origin| origin.address)
                .map(|address| address.to_string()),
            user_agent: context
                .origin()
                .and_then(|origin| origin.user_agent.as_deref()),
            reported_location: context
                .origin()
                .and_then(|origin| origin.reported_location.as_deref()),
            connected_client: context.connected_client(),
        })
        .returning(audit_events::id)
        .get_result(connection)
        .await
}

#[cfg(test)]
mod tests {
    use super::{
        ACCOUNT_DELETED, AVATAR_REFUSED, AVATAR_REMOVED, AVATAR_UPLOADED, INVITATION_RESENT,
        LEGAL_DOCUMENT_ACCEPTED, MEMBER_ROLE_CHANGED, OAUTH_CODE_REUSED, OAUTH_GRANTED,
        OAUTH_REFRESH_REUSED, OAUTH_REVOKED, ORGANIZATION_RENAMED, PASSWORD_CHANGED,
        PASSWORD_TEMPORARY_SET, SESSION_CREATED, SUBSCRIPTION_CANCELED, SUBSCRIPTION_ITEMS_CHANGED,
        TEAM_RENAMED, WALLET_AUTO_RECHARGE_CHANGED, WALLET_AUTO_RECHARGE_FAILED, WALLET_RECHARGED,
        WALLET_REFUND_REVERSED, WALLET_REFUNDED, WALLET_TOPPED_UP,
    };

    /// The framework's verbs are dotted, so a reader can tell one from the bare
    /// lifecycle action a scaffolded model records.
    #[test]
    fn every_framework_verb_is_a_dotted_pair() {
        for action in [
            TEAM_RENAMED,
            ORGANIZATION_RENAMED,
            MEMBER_ROLE_CHANGED,
            PASSWORD_CHANGED,
            ACCOUNT_DELETED,
            SESSION_CREATED,
            LEGAL_DOCUMENT_ACCEPTED,
            INVITATION_RESENT,
            PASSWORD_TEMPORARY_SET,
            OAUTH_GRANTED,
            OAUTH_REVOKED,
            OAUTH_CODE_REUSED,
            OAUTH_REFRESH_REUSED,
            AVATAR_UPLOADED,
            AVATAR_REMOVED,
            AVATAR_REFUSED,
            SUBSCRIPTION_ITEMS_CHANGED,
            SUBSCRIPTION_CANCELED,
            WALLET_TOPPED_UP,
            WALLET_RECHARGED,
            WALLET_REFUNDED,
            WALLET_REFUND_REVERSED,
            WALLET_AUTO_RECHARGE_CHANGED,
            WALLET_AUTO_RECHARGE_FAILED,
        ] {
            let (noun, verb) = action
                .split_once('.')
                .unwrap_or_else(|| panic!("{action} must be <noun>.<verb>"));
            assert!(!noun.is_empty(), "{action}");
            assert!(!verb.is_empty(), "{action}");
            assert!(
                !verb.contains('.'),
                "{action} must carry exactly one separator",
            );
        }
    }
}
