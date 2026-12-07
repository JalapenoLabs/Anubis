// Copyright © 2026 Jalapeno Labs

import type { Plugin, ResolvedConfig } from 'vite'

// Core
import { copyFile, mkdir, readdir, rename, rm } from 'node:fs/promises'
import { dirname, join, relative, resolve } from 'node:path'

/**
 * The Vite plugins of `@jalapenolabs/anubis`, for an application's
 * `vite.config.ts`.
 *
 * A separate entry (`@jalapenolabs/anubis/vite`) because it runs in Node at
 * build time, and the package's main entry runs in the browser.
 */

export type AnubisSourceMapsOptions = {
  /**
   * Where the maps go, relative to the Vite root. Defaults to `sourcemaps`,
   * beside `dist`; point the server's `SOURCE_MAPS_DIR` at the same place.
   */
  directory?: string
}

/** Where the maps go when nothing else is said, relative to the Vite root. */
export const DEFAULT_SOURCE_MAPS_DIRECTORY = 'sourcemaps'

/**
 * Builds source maps, and keeps them out of what is served.
 *
 * Sets `build.sourcemap` to `'hidden'`, so the bundle names no map and a
 * browser never asks for one, then moves every `.map` the build wrote from
 * the output directory into `directory`, keeping its relative path. The
 * server reads them there (`SOURCE_MAPS_DIR`) to map a browser's stack back
 * to source before a fault is filed; nothing serves them, so the
 * application's source is never published with its bundle.
 *
 * ```ts
 * import { anubisSourceMaps } from '@jalapenolabs/anubis/vite'
 *
 * export default defineConfig({ plugins: [react(), anubisSourceMaps()] })
 * ```
 */
export function anubisSourceMaps(options: AnubisSourceMapsOptions = {}): Plugin {
  let config: ResolvedConfig | undefined

  function target() {
    const root = config?.root ?? process.cwd()
    return resolve(root, options.directory ?? DEFAULT_SOURCE_MAPS_DIRECTORY)
  }

  return {
    name: 'anubis-source-maps',
    apply: 'build',
    config() {
      return { build: { sourcemap: 'hidden' }}
    },
    configResolved(resolved) {
      config = resolved
    },
    async buildStart() {
      // A map from an earlier build describes a bundle no deploy serves.
      await rm(target(), { recursive: true, force: true })
    },
    async writeBundle(output) {
      const outDirectory = output.dir ?? resolve(config?.root ?? process.cwd(), config?.build.outDir ?? 'dist')
      const moved = await moveSourceMaps(outDirectory, target())
      config?.logger.info(`anubis: moved ${moved} source maps out of ${relative(process.cwd(), outDirectory) || '.'}`)
    },
  }
}

/**
 * Moves every `.map` under `from` to the same relative path under `to`,
 * answering how many it moved.
 */
export async function moveSourceMaps(from: string, to: string): Promise<number> {
  let moved = 0
  for (const path of await mapsUnder(from)) {
    const destination = join(to, relative(from, path))
    await mkdir(dirname(destination), { recursive: true })
    try {
      await rename(path, destination)
    }
    catch (error) {
      // A rename cannot cross filesystems, which a build in a container can.
      const crossesFilesystems = error instanceof Error && 'code' in error && error.code === 'EXDEV'
      if (!crossesFilesystems) {
        throw error
      }
      await copyFile(path, destination)
      await rm(path)
    }
    moved += 1
  }
  return moved
}

/** Every `.map` file under `directory`. */
async function mapsUnder(directory: string): Promise<string[]> {
  const found: string[] = []
  for (const entry of await readdir(directory, { withFileTypes: true })) {
    const path = join(directory, entry.name)
    if (entry.isDirectory()) {
      found.push(...await mapsUnder(path))
      continue
    }
    if (entry.isFile() && entry.name.endsWith('.map')) {
      found.push(path)
    }
  }
  return found
}
