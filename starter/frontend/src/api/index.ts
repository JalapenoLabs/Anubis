// Copyright © 2026 Jalapeno Labs

// Utility
import ky from 'ky'

// Misc
import { createAnubisApi, createAnubisPlatformApi, legalAcceptanceHook } from '@jalapenolabs/anubis'

/**
 * Hooks every client below shares.
 *
 * The legal gate can answer any authenticated request once a new version of a
 * document is published, so every client refreshes the current user when it
 * does, which opens the acceptance modal. See docs/legal.md in the framework.
 */
const hooks = {
  afterResponse: [ legalAcceptanceHook() ],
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
 * The client for the application's own endpoints, mounted under `/account`.
 *
 * Sessions ride on the HttpOnly cookie the framework sets, so no token is
 * handled here. Route functions live in `api/routes`, one module per model,
 * and `anubis scaffold model` writes a new one per model it generates.
 */
export const appClient = ky.create({
  prefix: '/account/',
  // Application outcomes (403, 404, 400) are modeled responses, not retryable
  // transport failures.
  retry: 0,
  hooks,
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
  prefix: '/developers/',
  retry: 0,
  hooks,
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
