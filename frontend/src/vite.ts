// Copyright © 2026 Jalapeno Labs

import type { Plugin, ResolvedConfig } from 'vite'

// Core
import { copyFile, mkdir, readdir, rename, rm, writeFile } from 'node:fs/promises'
import { dirname, join, relative, resolve } from 'node:path'

/**
 * The Vite plugins of `@jalapenolabs/anubis`, for an application's
 * `vite.config.ts`.
 *
 * A separate entry (`@jalapenolabs/anubis/vite`) because it runs in Node at
 * build time, and the package's main entry runs in the browser.
 */

export type AnubisBuildOptions = {
  /**
   * The release this build belongs to, such as the package's version. The
   * build's name is it and when it was built (`0.1.0+lx3k9a2b`), so two
   * deploys of one release are still two builds: a tab running the first is
   * told apart from the second however rarely the version is bumped. The
   * bundle reads the name as `import.meta.env.ANUBIS_BUILD`, and the server
   * reads it beside the maps, so a report names the build it came from and
   * the server knows the build it serves from the one place.
   */
  build: string
  /**
   * Where the maps go, relative to the Vite root. Defaults to `sourcemaps`,
   * beside `dist`; point the server's `SOURCE_MAPS_DIR` at the same place.
   */
  directory?: string
}

/** Where the maps go when nothing else is said, relative to the Vite root. */
export const DEFAULT_SOURCE_MAPS_DIRECTORY = 'sourcemaps'

/** The file beside the maps naming the build, which the server reads. */
export const BUILD_FILE = 'build.txt'

/**
 * Names the build, and keeps its source maps out of what is served.
 *
 * - **The build's name**, the release and when it was built, is defined as
 *   `import.meta.env.ANUBIS_BUILD`, for the error reporter's `build`, and
 *   written to `build.txt` beside the maps, where the server reads the build
 *   it serves (`SOURCE_MAPS_DIR`).
 * - **Source maps** are built hidden (`build.sourcemap: 'hidden'`), so the
 *   bundle names no map and a browser never asks for one, then every `.map`
 *   the build wrote is moved from the output directory into `directory`,
 *   keeping its relative path. The server maps a browser's stack back to
 *   source through them before a fault is filed; nothing serves them, so the
 *   application's source is never published with its bundle.
 * - **A map left behind fails the build.** Once every plugin has written, the
 *   output directory is searched again, so a later step that adds a map back
 *   is caught here rather than in production.
 *
 * ```ts
 * import { anubisBuild } from '@jalapenolabs/anubis/vite'
 * import { version } from './package.json'
 *
 * export default defineConfig({ plugins: [react(), anubisBuild({ build: version })] })
 * ```
 */
export function anubisBuild(options: AnubisBuildOptions): Plugin {
  let config: ResolvedConfig | undefined
  const build = `${options.build}+${Date.now().toString(36)}`

  function target() {
    const root = config?.root ?? process.cwd()
    return resolve(root, options.directory ?? DEFAULT_SOURCE_MAPS_DIRECTORY)
  }

  function outDirectory() {
    return resolve(config?.root ?? process.cwd(), config?.build.outDir ?? 'dist')
  }

  return {
    name: 'anubis-build',
    apply: 'build',
    config() {
      return {
        build: { sourcemap: 'hidden' },
        define: { 'import.meta.env.ANUBIS_BUILD': JSON.stringify(build) },
      }
    },
    configResolved(resolved) {
      config = resolved
    },
    async buildStart() {
      // A map from an earlier build describes a bundle no deploy serves.
      await rm(target(), { recursive: true, force: true })
    },
    async writeBundle(output) {
      const from = output.dir ?? outDirectory()
      const moved = await moveSourceMaps(from, target())
      await mkdir(target(), { recursive: true })
      await writeFile(join(target(), BUILD_FILE), `${build}\n`)
      const shown = relative(process.cwd(), from) || '.'
      config?.logger.info(`anubis: moved ${moved} source maps of build ${build} out of ${shown}`)
    },
    closeBundle: {
      order: 'post',
      sequential: true,
      async handler() {
        let left: string[]
        try {
          left = await mapsUnder(outDirectory())
        }
        catch (error) {
          // A build that failed before writing has no output to search.
          const isMissing = error instanceof Error && 'code' in error && error.code === 'ENOENT'
          if (!isMissing) {
            throw error
          }
          console.debug('anubis: no build output to search for source maps', outDirectory())
          return
        }
        if (left.length) {
          throw new Error(
            `anubis: ${left.length} source maps would be served with the bundle (${left.join(', ')}). `
            + 'Something after anubisBuild() wrote them; it must not.',
          )
        }
      },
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
