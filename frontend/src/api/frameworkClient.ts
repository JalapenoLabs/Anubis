// Copyright © 2026 Jalapeno Labs

import type { Hooks, KyInstance } from 'ky'

// Utility
import ky from 'ky'

export type AnubisApiOptions = {
  /** Path or URL the framework routes are mounted under. Defaults to same-origin. */
  prefix?: string
  /**
   * ky hooks run on every framework request, the same hooks an application
   * gives its own clients: a `beforeRequest` that adds a header, such as the
   * `X-Reported-Location` the audit log records on a sign-in, or an
   * `afterResponse` that reports a failure. The client sets none of its own,
   * so these are the only ones. A hook must never throw: a throw rejects the
   * request it was decorating.
   */
  hooks?: Hooks
}

/**
 * The ky instance every framework client sends through, and the prefix it uses.
 *
 * Shared by `createAnubisApi` and `createAnubisPlatformApi`, so both read the
 * same options the same way.
 */
export function frameworkClient(options: AnubisApiOptions): { client: KyInstance, prefix: string } {
  // A trailing slash makes every path a plain suffix, whether the application
  // mounted the framework at the origin root or behind a path.
  const prefix = (options.prefix ?? '/').replace(/\/?$/, '/')

  const client = ky.create({
    prefix,
    // Auth outcomes (401, 409, 400) are modeled responses, not retryable
    // transport failures.
    retry: 0,
    hooks: options.hooks,
  })

  return { client, prefix }
}
