// Copyright © 2026 Jalapeno Labs

import type { KyInstance } from 'ky'

/**
 * The public settings the credentials store serves at `/platform/public-settings`.
 *
 * The one route under `/platform` any browser may read, which is why it sits
 * in the general client while the operator routes have a client of their own.
 */
export function createPublicSettingsRoutes(client: KyInstance) {
  /** The public settings, by name, such as an analytics measurement id. */
  async function getPublicSettings(): Promise<Record<string, string>> {
    const response = await client
      .get('platform/public-settings')
      .json<{ settings: Record<string, string> }>()
    return response.settings
  }

  return { getPublicSettings } as const
}
