// Copyright © 2026 Jalapeno Labs

import type { ComponentType, LazyExoticComponent } from 'react'

// Core
import { lazy } from 'react'

/**
 * A script or stylesheet chunk that failed to load, as each browser and
 * bundler words it. The server reads the same words.
 */
export const CHUNK_FAILURE = new RegExp([
  // Chrome, Firefox, and Safari, importing a lazy chunk.
  'failed to fetch dynamically imported module',
  'error loading dynamically imported module',
  'importing a module script failed',
  // Vite preloading a chunk's stylesheet.
  'unable to preload css',
  // webpack.
  'chunkloaderror',
  'loading (?:css )?chunk \\S+ failed',
].join('|'), 'i')

/** Where a tab remembers which builds it already reloaded away from. */
const RELOADED_KEY = 'anubis:reloaded-for-build:'

/**
 * Builds the `lazy` of an application whose deploys remove the chunks the
 * previous build named.
 *
 * After a deploy, a tab still running the previous build asks for a route's
 * chunk the deploy removed. Reporting that would file a fault in every open
 * tab after every deploy, so a chunk that fails to load reloads the page once
 * onto the deployed build instead, reporting nothing while it does:
 *
 * - **Once per build.** The tab remembers, for the session, that this build
 *   reloaded, so it cannot loop. A chunk that fails again on a build that
 *   already reloaded is thrown and reported: the deploy really lacks the file.
 * - **Only when a reload can help.** Offline, or with the session's storage
 *   blocked, it is thrown for the error screen to show and marked so the
 *   reporter leaves it out: nothing about it is the application's fault.
 */
export function createLazyWithReload(build: string, unreportable: WeakSet<object>) {
  const key = `${RELOADED_KEY}${build}`

  return function lazyWithReload<Props>(
    load: () => Promise<{ default: ComponentType<Props> }>,
  ): LazyExoticComponent<ComponentType<Props>> {
    return lazy(async () => {
      try {
        return await load()
      }
      catch (error) {
        if (!(error instanceof Error) || !CHUNK_FAILURE.test(String(error))) {
          throw error
        }
        if (!navigator.onLine) {
          unreportable.add(error)
          throw error
        }

        let reloaded: boolean
        try {
          reloaded = sessionStorage.getItem(key) !== null
          if (!reloaded) {
            sessionStorage.setItem(key, String(Date.now()))
          }
        }
        catch (storageError) {
          console.debug('A chunk failed to load, and blocked storage leaves no way to reload once', storageError)
          unreportable.add(error)
          throw error
        }
        if (reloaded) {
          // This build already reloaded once, so the deploy lacks the file.
          throw error
        }

        window.location.reload()
        // The page is going; nothing renders in the meantime.
        return new Promise<never>(() => {})
      }
    })
  }
}
