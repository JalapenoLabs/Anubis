// Copyright © 2026 Jalapeno Labs

import type { PermissionAction } from './roles.generated'

// Misc
import { RoleGrants } from './roles.generated'

/** The generated grants, read by any role key rather than only a declared one. */
const grantsByRole: Record<
  string,
  Partial<Record<string, readonly PermissionAction[]>> | undefined
> = RoleGrants

/**
 * Whether the account's platform roles grant `action` on `subject`.
 *
 * The same question the server's `PlatformMember` guard asks of `roles.yml`,
 * answered from the module generated from it, so the operator screens draw
 * only what the server would let this account do. It mirrors the server's
 * answer rather than replacing it: every route still asks.
 */
export function platformRolesAllow(
  platformRoles: readonly string[],
  action: PermissionAction,
  subject: string,
): boolean {
  return platformRoles.some((role) => Boolean(grantsByRole[role]?.[subject]?.includes(action)))
}
