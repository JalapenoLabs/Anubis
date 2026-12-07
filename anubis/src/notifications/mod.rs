//! In-app notifications: a framework-owned inbox with a realtime bell.
//!
//! A notification is one row addressed to one person. The framework writes
//! them for the things it owns (invitations, roles, failing webhook
//! endpoints), an application writes its own with [`notify`], and every
//! recipient reads theirs through the session-authenticated endpoints
//! [`router`] mounts under `/account`. The whole design is written up for
//! application authors in `docs/notifications.md`.
//!
//! # Emitting
//!
//! [`notify`] is the whole producer surface, and it is [`webhooks::emit`]'s
//! sibling: the insert rides the caller's own `connection`, so a notice
//! commits with the write that caused it. A rolled-back write notifies nobody,
//! and a committed write never loses its notice.
//!
//! ```ignore
//! anubis::notifications::notify(
//!     connection,
//!     NewNotification {
//!         user_id: assignee_id,
//!         team_id: Some(team.id),
//!         kind: "project.assigned",
//!         title: &format!("{} assigned you {}", actor.email, project.name),
//!         body: None,
//!         href: Some(&format!("/projects/{}", project.id)),
//!     },
//! )
//! .await?;
//! ```
//!
//! The scaffolder deliberately emits nothing. What a model notifies about, and
//! whom, is a product decision, the same line the framework draws for billing
//! limits: `anubis scaffold model` writes the `webhooks::emit` calls, because
//! an event type is mechanical, and leaves notifications to the author.
//!
//! # Kinds
//!
//! [`Notification::kind`] is a machine-readable `<subject>.<event>` type, and
//! the framework's own are the constants below. The stored `title` and `body`
//! are English, written when the notice was: an application with a translated
//! inbox looks its copy up by `kind` and renders that instead, which is the
//! same rule that keeps enum values out of locale files.
//!
//! # Delivering
//!
//! The row is the delivery. On top of it, [`notify`] enqueues a
//! [`PingRecipient`] job so a [`Pinger`] can publish on the recipient's
//! `user:{user_id}:notifications` channel once the transaction commits; see
//! [`ping`] for why a publish cannot happen where the row is written. Nothing
//! durable rides the stream: the ping says "look again", and the browser does.
//!
//! [`webhooks::emit`]: crate::webhooks::emit

mod model;
mod ping;
mod routes;

use diesel::prelude::*;
use diesel_async::{AsyncPgConnection, RunQueryDsl};
use uuid::Uuid;

use crate::jobs;
use crate::roles::{Action, RoleSet};
use crate::schema::users;

#[doc(inline)]
pub use model::{NewNotification, Notification};
#[doc(inline)]
pub use ping::{PingRecipient, Pinger, QUEUE, TOPIC};
#[doc(inline)]
pub use routes::router;

/// Somebody with an account was invited to a team or an organization.
///
/// Sent at invitation time, and only to an address that already has an
/// account: an invitation to a stranger is an email and nothing else, because
/// there is no inbox to write to yet.
pub const INVITATION_RECEIVED: &str = "invitation.received";

/// An invitation was claimed, told to the admins of what was joined.
pub const INVITATION_CLAIMED: &str = "invitation.claimed";

/// A member's roles were changed, told to that member.
pub const MEMBERSHIP_ROLES_CHANGED: &str = "membership.roles_changed";

/// An outgoing webhook delivery ran out of attempts, told to team admins.
pub const WEBHOOK_DELIVERY_FAILED: &str = "webhook.delivery_failed";

/// A spend took an organization's credit below the wallet's low-balance mark,
/// told to its administrators.
pub const WALLET_LOW_BALANCE: &str = "wallet.low_balance";

/// A recharge was refused at Stripe and auto-recharge turned off, told to the
/// organization's administrators.
pub const WALLET_RECHARGE_FAILED: &str = "wallet.recharge_failed";

/// A stored credential's expiry is 14, 7, or 1 days away, told to operators.
///
/// The kind its staff-channel event carries too. See [`crate::credentials`].
pub const CREDENTIAL_EXPIRING: &str = crate::credentials::EXPIRING;

/// A provider refused a stored credential for the first time since it last
/// worked, told to operators. See [`crate::credentials`].
pub const CREDENTIAL_FAILED: &str = crate::credentials::FAILED;

/// A staff channel was paused because its service refused its address or it
/// kept failing, told to operators. See [`crate::staff_channels`].
pub const STAFF_CHANNEL_PAUSED: &str = "staff_channel.paused";

/// Writes one notification and asks its recipient's browsers to refetch.
///
/// The insert and the ping's enqueue both ride `connection`, which is the
/// point of keeping notifications in Postgres beside the queue: notifying
/// inside the transaction that wrote a record means a rolled-back write
/// notifies nobody, and a committed write never loses its notice.
///
/// Returns the stored row, which is what the recipient will read.
///
/// # Errors
/// Returns the underlying query error when the insert or the enqueue fails.
/// Returning a query error is deliberate: the caller is already inside a
/// Diesel transaction, so the failure joins the rollback of the write it
/// belongs to rather than needing an error type of its own.
///
/// # Examples
/// ```ignore
/// connection
///     .transaction::<_, diesel::result::Error, _>(async |connection| {
///         let project = insert_project(connection).await?;
///         anubis::notifications::notify(
///             connection,
///             anubis::notifications::NewNotification {
///                 user_id: lead_id,
///                 team_id: Some(team_id),
///                 kind: "project.assigned",
///                 title: "A project was assigned to you",
///                 body: None,
///                 href: None,
///             },
///         )
///         .await?;
///         Ok(project)
///     })
///     .await?;
/// ```
pub async fn notify(
    connection: &mut AsyncPgConnection,
    notification: NewNotification<'_>,
) -> QueryResult<Notification> {
    let user_id = notification.user_id;
    let stored = model::insert(connection, notification).await?;
    jobs::enqueue_query(connection, &PingRecipient { user_id }).await?;
    Ok(stored)
}

/// The users who administer `team_id`, the audience for a team-wide notice.
///
/// The holders of the administrator role team-wide, through claimed
/// memberships only: an invited seat has nobody behind it to read an inbox.
/// Ordered by id so a caller notifying several people writes their rows in a
/// stable order.
///
/// # Errors
/// Returns the underlying query error, for the same reason [`notify`] does.
pub async fn team_admins(
    connection: &mut AsyncPgConnection,
    team_id: Uuid,
) -> QueryResult<Vec<Uuid>> {
    crate::tenancy::team_administrators(connection, team_id).await
}

/// The users who administer `organization_id`.
///
/// The organization-level counterpart of [`team_admins`]: the holders of the
/// administrator role organization-wide.
///
/// # Errors
/// Returns the underlying query error, for the same reason [`notify`] does.
pub async fn organization_admins(
    connection: &mut AsyncPgConnection,
    organization_id: Uuid,
) -> QueryResult<Vec<Uuid>> {
    crate::tenancy::organization_administrators(connection, organization_id).await
}

/// The operators whose platform roles allow `action` on `subject`.
///
/// The audience for news about the deployment itself, such as a credential
/// refused or a staff channel paused: platform roles live on the account, so
/// the candidates are every account holding one, and `roles` decides which of
/// them may act on the subject. Ordered by id, as [`team_admins`] is.
///
/// # Errors
/// Returns the underlying query error, for the same reason [`notify`] does.
pub async fn platform_operators(
    connection: &mut AsyncPgConnection,
    roles: &RoleSet,
    action: Action,
    subject: &str,
) -> QueryResult<Vec<Uuid>> {
    let candidates: Vec<(Uuid, Vec<String>)> = users::table
        .filter(users::platform_roles.ne(Vec::<String>::new()))
        .order(users::id.asc())
        .select((users::id, users::platform_roles))
        .load(connection)
        .await?;

    Ok(candidates
        .into_iter()
        .filter(|(_id, held)| roles.can(held, action, subject))
        .map(|(id, _held)| id)
        .collect())
}

/// The path a team's settings screen is served at.
///
/// The framework stores rendered notifications, so it has to name the screen a
/// notice points at. This is a contract with the stamped application's
/// `UrlTree`, the same one `anubis::billing` relies on when it hands Stripe a
/// return URL: an application that renames the route updates both.
pub(crate) fn team_settings_href(team_id: Uuid) -> String {
    format!("/teams/{team_id}/settings")
}

/// The path a team's Developers screen is served at. See [`team_settings_href`].
pub(crate) fn team_developers_href(team_id: Uuid) -> String {
    format!("/teams/{team_id}/developers")
}

/// The path an organization's settings screen is served at.
/// See [`team_settings_href`].
pub(crate) fn organization_settings_href(organization_id: Uuid) -> String {
    format!("/organizations/{organization_id}/settings")
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::{
        INVITATION_CLAIMED, INVITATION_RECEIVED, MEMBERSHIP_ROLES_CHANGED, WALLET_LOW_BALANCE,
        WALLET_RECHARGE_FAILED, WEBHOOK_DELIVERY_FAILED, organization_settings_href,
        team_developers_href, team_settings_href,
    };

    #[test]
    fn every_framework_kind_is_subject_and_event() {
        for kind in [
            INVITATION_RECEIVED,
            INVITATION_CLAIMED,
            MEMBERSHIP_ROLES_CHANGED,
            WEBHOOK_DELIVERY_FAILED,
            WALLET_LOW_BALANCE,
            WALLET_RECHARGE_FAILED,
        ] {
            let (subject, event) = kind.split_once('.').expect("a kind carries one dot");
            assert!(!subject.is_empty(), "{kind} names a subject");
            assert!(!event.is_empty(), "{kind} names an event");
            assert!(
                kind.chars().all(|character| {
                    character.is_ascii_lowercase() || character == '_' || character == '.'
                }),
                "{kind} is lowercase snake case, so a locale key can be built from it",
            );
        }
    }

    #[test]
    fn hrefs_are_application_paths_rather_than_urls() {
        let id = Uuid::new_v4();

        for href in [
            team_settings_href(id),
            team_developers_href(id),
            organization_settings_href(id),
        ] {
            assert!(href.starts_with('/'), "{href} must be a path");
            assert!(
                href.contains(&id.to_string()),
                "{href} must name the tenant"
            );
        }
    }
}
