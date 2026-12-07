//! Creating organizations and teams, at signup and on demand.
//!
//! Registration bootstraps a personal organization so solo use needs no
//! tenancy ceremony; the management endpoints create further organizations
//! and teams through the same functions, so every organization in the system
//! looks alike and every creator ends up holding the administrator role over
//! what they created.

use diesel::prelude::*;
use diesel_async::{AsyncPgConnection, RunQueryDsl};
use serde_json::json;
use uuid::Uuid;

use crate::auth::User;
use crate::schema::{
    organization_memberships, organizations, sub_tenants, team_memberships, teams,
};
use crate::staff_channels;
use crate::tenancy::grants::{self, Holder};
use crate::tenancy::model::{
    NewOrganization, NewOrganizationMembership, NewSubTenant, NewTeam, NewTeamMembership,
    Organization, SubTenant, Team,
};
use crate::tenancy::role;

/// Name of the team every new organization starts with.
const DEFAULT_TEAM_NAME: &str = "General";

/// Name of the sub-tenant every new organization starts with.
///
/// The tier is invisible to an application that never surfaces it, so this
/// name is only ever read by one that does, where "Main" is what a first
/// project is usually called before somebody renames it.
const DEFAULT_SUB_TENANT_NAME: &str = "Main";

/// Creates the personal organization, default team, and admin memberships.
///
/// Every user gets this at signup so solo use has zero tenancy ceremony: the
/// organization is named after the email's local part and holds one team. The
/// caller runs this inside the same transaction that inserts the user, so a
/// half-bootstrapped account can never exist.
///
/// It is also the one step every new account takes, however it was made (a
/// registration, a first OpenID Connect sign-in, an accepted platform
/// invitation, or the boot appointing the first operator), so it is where the
/// staff channels hear `account.signed_up`. The event carries the account's
/// id and its address's domain, never the address, and the personal
/// organization is part of the sign-up rather than an `organization.created`
/// of its own.
pub(crate) async fn create_personal_organization(
    connection: &mut AsyncPgConnection,
    user: &User,
) -> Result<(Organization, Team), diesel::result::Error> {
    // Registration validated the email, so the local part is non-empty.
    let name = user.email.split('@').next().unwrap_or("Personal");
    let created = create_organization(connection, user.id, name).await?;

    let email_domain = user.email.rsplit_once('@').map(|(_local, domain)| domain);
    staff_channels::emit(
        connection,
        staff_channels::ACCOUNT_SIGNED_UP,
        &json!({ "user_id": user.id, "email_domain": email_domain }),
    )
    .await?;
    Ok(created)
}

/// Creates an organization with its roles, its default sub-tenant, and team.
///
/// The personal organization at signup and an organization created later are
/// the same thing; nothing marks one as special. Run it in a transaction so an
/// organization without its team, or without its administrator, can never
/// exist.
///
/// The organization starts with its two structural roles, and the owner holds
/// the administrator role over it and over its team. The rest of the
/// recommended roles are offered the first time the tenancy surface reads the
/// organization's roles (see [`role`]), which is what lets registration create
/// an organization without the application's `roles.yml` in hand.
///
/// The default sub-tenant is what keeps the tier optional: an application that
/// never surfaces it still has a complete ownership chain to point at, and one
/// that does starts with a project rather than an empty organization. The
/// default team is left organization-level, so it is inherited by every
/// sub-tenant created later, which is the reach a team has today.
pub(crate) async fn create_organization(
    connection: &mut AsyncPgConnection,
    owner: Uuid,
    name: &str,
) -> Result<(Organization, Team), diesel::result::Error> {
    let organization: Organization = diesel::insert_into(organizations::table)
        .values(NewOrganization { name })
        .returning(Organization::as_returning())
        .get_result(connection)
        .await?;

    let administrator = role::seed_structural(connection, organization.id).await?;
    let membership_id: Uuid = diesel::insert_into(organization_memberships::table)
        .values(NewOrganizationMembership {
            organization_id: organization.id,
            user_id: owner,
        })
        .returning(organization_memberships::id)
        .get_result(connection)
        .await?;
    grants::grant(
        connection,
        organization.id,
        administrator.id,
        Holder::Organization { membership_id },
        None,
    )
    .await?;

    create_sub_tenant(connection, organization.id, DEFAULT_SUB_TENANT_NAME).await?;

    let team = create_team(connection, organization.id, DEFAULT_TEAM_NAME, None, owner).await?;

    Ok((organization, team))
}

/// Creates a sub-tenant in an organization.
///
/// Nobody is enrolled in it: an organization admin bypasses the tier and a
/// full member cascades into it, so a membership row here would be a second
/// copy of a fact the resolver already reads. Guests are enrolled by name,
/// which is a deliberate act rather than a side effect of creation.
pub(crate) async fn create_sub_tenant(
    connection: &mut AsyncPgConnection,
    organization_id: Uuid,
    name: &str,
) -> Result<SubTenant, diesel::result::Error> {
    diesel::insert_into(sub_tenants::table)
        .values(NewSubTenant {
            organization_id,
            name,
        })
        .returning(SubTenant::as_returning())
        .get_result(connection)
        .await
}

/// Creates a team in an organization, with `owner` as its administrator.
///
/// `sub_tenant` scopes the team to one sub-tenant; `None` leaves it
/// organization-level, which every sub-tenant inherits.
pub(crate) async fn create_team(
    connection: &mut AsyncPgConnection,
    organization_id: Uuid,
    name: &str,
    sub_tenant: Option<Uuid>,
    owner: Uuid,
) -> Result<Team, diesel::result::Error> {
    let team: Team = diesel::insert_into(teams::table)
        .values(NewTeam {
            organization_id,
            name,
            sub_tenant_id: sub_tenant,
        })
        .returning(Team::as_returning())
        .get_result(connection)
        .await?;

    let membership_id: Uuid = diesel::insert_into(team_memberships::table)
        .values(NewTeamMembership {
            team_id: team.id,
            user_id: Some(owner),
        })
        .returning(team_memberships::id)
        .get_result(connection)
        .await?;
    let administrator = role::administrator_role(connection, organization_id).await?;
    grants::grant(
        connection,
        organization_id,
        administrator.id,
        Holder::Team {
            team_id: team.id,
            membership_id,
            resource_id: None,
        },
        None,
    )
    .await?;

    Ok(team)
}
