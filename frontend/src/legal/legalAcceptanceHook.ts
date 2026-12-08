// Copyright © 2026 Jalapeno Labs

import type { AfterResponseHook } from 'ky'

// Utility
import { mutate } from 'swr'

// Misc
import { LEGAL_ACCEPTANCE_REQUIRED } from '../api/errors'
import { CURRENT_USER_KEY } from '../react/useCurrentUser'

/** The status the legal gate answers with. */
const FORBIDDEN = 403

/**
 * A ky `afterResponse` hook that reopens the acceptance modal whenever the
 * legal gate answers.
 *
 * A new version can be published while a page is open, and the next request
 * is the first to learn of it: it answers `403` with
 * `LEGAL_ACCEPTANCE_REQUIRED`. The hook refreshes the current user, whose
 * `pendingLegalDocuments` open `LegalAcceptanceModal`. Add it to every ky
 * client the application builds, the framework's included, because the gate
 * answers on any of them:
 *
 * ```ts
 * const hooks = { afterResponse: [ legalAcceptanceHook() ] }
 * export const api = createAnubisApi({ hooks })
 * export const appClient = ky.create({ prefix: '/account/', retry: 0, hooks })
 * ```
 *
 * Pass `onRequired` to do something else, such as refreshing through an SWR
 * cache other than the default one.
 */
export function legalAcceptanceHook(
  onRequired: () => unknown = () => mutate(CURRENT_USER_KEY),
): AfterResponseHook {
  return async (state) => {
    if (state.response.status !== FORBIDDEN) {
      return
    }
    try {
      // Read from a copy, so the caller still gets a body to parse.
      const body: unknown = await state.response.clone().json()
      if (typeof body === 'object' && body !== null && 'code' in body && body.code === LEGAL_ACCEPTANCE_REQUIRED) {
        await onRequired()
      }
    }
    catch (error) {
      // A 403 without a JSON body is somebody else's refusal, not the gate's.
      console.debug('A 403 carried no JSON body to check for the legal gate', error)
    }
  }
}
