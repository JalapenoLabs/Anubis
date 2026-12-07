// Copyright © 2026 Jalapeno Labs

import type { AnubisApiOptions } from './frameworkClient'

// Misc
import { frameworkClient } from './frameworkClient'
import { createPlatformCredentialRoutes } from './routes/platformCredentialRoutes'
import { createPlatformStaffChannelRoutes } from './routes/platformStaffChannelRoutes'

/**
 * Builds the typed client for the platform tier's operator routes.
 *
 * Apart from `createAnubisApi` so that a customer-facing build which never
 * calls this carries none of the operator routes: an application builds it
 * only where its operators work, an operator page or a staff app of its own.
 * Takes the same options, and sends through the same session cookie.
 */
export function createAnubisPlatformApi(options: AnubisApiOptions = {}) {
  const { client } = frameworkClient(options)

  return {
    ...createPlatformCredentialRoutes(client),
    ...createPlatformStaffChannelRoutes(client),
  } as const
}

export type AnubisPlatformApi = ReturnType<typeof createAnubisPlatformApi>
