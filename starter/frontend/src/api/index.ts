// Copyright © 2026 Jalapeno Labs

import type { Options } from 'ky'

// Utility
import ky from 'ky'

// Misc
import {
  CLIENT_TIMEOUT,
  createAnubisApi,
  createAnubisPlatformApi,
  legalAcceptanceHook,
  untimedUploads,
} from '@jalapenolabs/anubis'
import { errorReporter } from '../reporting'

/**
 * Hooks every client below shares.
 *
 * The error reporter's, so a 5xx only the browser saw, or a request that never
 * got an answer, is reported whichever client met it. And the legal gate's,
 * which can answer any authenticated request once a new version of a document
 * is published: every client refreshes the current user when it does, which
 * opens the acceptance modal. Both read an answer, so both sit in
 * `afterResponse`. See docs/reporting.md and docs/legal.md in the framework.
 */
const hooks = {
  ...errorReporter.hooks,
  afterResponse: [ ...errorReporter.hooks.afterResponse, legalAcceptanceHook() ],
}

// The vite dev server proxies the backend routes; in production the backend
// serves the SPA, so same-origin works everywhere.
export const api = createAnubisApi({ hooks })

/**
 * The client for the platform tier's operator routes, such as the credentials.
 *
 * Its own client because the general one carries no operator routes: an
 * application that keeps its operator screens in a separate staff app builds
 * this only there, and its customer build never ships them.
 */
export const platformApi = createAnubisPlatformApi({ hooks })

/**
 * What the application's own clients share with the framework's: its wait for
 * an answer, under the server's own and past the holds a healthy request
 * meets, an upload left to take as long as its bytes do, and the hooks above.
 * ky's own ten seconds would report requests the server was about to answer
 * as faults.
 */
const clientDefaults = {
  // Application outcomes (403, 404, 400) are modeled responses, not retryable
  // transport failures.
  retry: 0,
  timeout: CLIENT_TIMEOUT,
  hooks: {
    ...hooks,
    init: [ untimedUploads, ...hooks.init ],
  },
} satisfies Options

/**
 * The client for the application's own endpoints, mounted under `/account`.
 *
 * Sessions ride on the HttpOnly cookie the framework sets, so no token is
 * handled here. Route functions live in `api/routes`, one module per model,
 * and `anubis scaffold model` writes a new one per model it generates.
 */
export const appClient = ky.create({
  ...clientDefaults,
  prefix: '/account/',
})

/**
 * The client for the Developers section, mounted under `/developers`.
 *
 * Platform application credentials and outgoing webhook subscriptions live
 * here: team-scoped, admin-only, and driven by the same session cookie as the
 * rest of the app. It is a second instance rather than a path off `appClient`
 * because the prefix is a different framework-mounted surface, not one of the
 * application's own models.
 */
export const developersClient = ky.create({
  ...clientDefaults,
  prefix: '/developers/',
})

/** The pagination object every list endpoint returns beside its records. */
export type Pagination = {
  page: number
  limit: number
  total_items: number
  total_pages: number
}

/** The query every list endpoint accepts; see `docs/api.md`. */
export type ListQuery = {
  page?: number
  limit?: number
  /** A whitelisted field name, prefixed with `-` for descending. */
  sort?: string
}

/** Drops absent entries so the request URL carries only what was asked for. */
export function toSearchParams(query: Record<string, string | number | undefined>) {
  const searchParams: Record<string, string> = {}
  for (const [ key, value ] of Object.entries(query)) {
    if (value !== undefined && value !== '') {
      searchParams[key] = String(value)
    }
  }
  return searchParams
}
