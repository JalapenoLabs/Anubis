// Copyright © 2026 Jalapeno Labs

import type { Hooks, InitHook, KyInstance } from 'ky'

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
   * request it was decorating. The client adds `untimedUploads` before any
   * `init` hook given here.
   */
  hooks?: Hooks
}

/**
 * How long a request waits for its answer, in milliseconds.
 *
 * Under the server's 30-second request timeout, so the two never give up on
 * one request together, and well past two holds a healthy request can meet:
 * Chrome pings an HTTP/2 connection idle for ten seconds before reusing it,
 * and resends over a new one if no answer comes, and a cold start holds
 * requests until the instance is ready. ky's own ten seconds gives up exactly
 * as those finish, and each would be reported as a fault that never was.
 */
export const CLIENT_TIMEOUT = 25_000

/**
 * A ky `init` hook that lets a request whose body is a file wait as long as
 * it takes: an upload's duration is the client's uplink, not the server's
 * doing, and the server leaves such a route untimed too. Add it to every
 * client that uploads.
 */
export const untimedUploads: InitHook = (options) => {
  const { body } = options
  if (body instanceof Blob || body instanceof FormData || body instanceof ReadableStream) {
    options.timeout = false
  }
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
    timeout: CLIENT_TIMEOUT,
    hooks: {
      ...options.hooks,
      init: [ untimedUploads, ...(options.hooks?.init ?? []) ],
    },
  })

  return { client, prefix }
}
