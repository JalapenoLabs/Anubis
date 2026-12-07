// Copyright © 2026 Jalapeno Labs

// Core
import { mkdir, mkdtemp, readdir, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { afterEach, beforeEach, describe, expect, it } from 'vitest'

// Misc
import { anubisSourceMaps, moveSourceMaps } from './vite'

type Context = {
  scratch: string
}

/** Every file under `directory`, relative to it, sorted. */
async function filesUnder(directory: string): Promise<string[]> {
  const entries = await readdir(directory, { recursive: true, withFileTypes: true })
  return entries
    .filter((entry) => entry.isFile())
    .map((entry) => join(entry.parentPath, entry.name).slice(directory.length + 1))
    .sort()
}

describe('moveSourceMaps', () => {
  beforeEach<Context>(async (context) => {
    context.scratch = await mkdtemp(join(tmpdir(), 'anubis-source-maps-'))
  })

  afterEach<Context>(async (context) => {
    await rm(context.scratch, { recursive: true, force: true })
  })

  it<Context>('should move every map out of the build and leave the bundle where it is served', async (context) => {
    const dist = join(context.scratch, 'dist')
    const maps = join(context.scratch, 'sourcemaps')
    await mkdir(join(dist, 'assets'), { recursive: true })
    await writeFile(join(dist, 'index.html'), '<script src="/assets/index-1a2b.js"></script>')
    await writeFile(join(dist, 'assets', 'index-1a2b.js'), 'throw 1')
    await writeFile(join(dist, 'assets', 'index-1a2b.js.map'), '{}')
    await writeFile(join(dist, 'assets', 'index-3c4d.css.map'), '{}')

    const moved = await moveSourceMaps(dist, maps)

    expect(moved).toBe(2)
    expect(await filesUnder(dist)).toEqual([ 'assets/index-1a2b.js', 'index.html' ])
    expect(await filesUnder(maps)).toEqual([ 'assets/index-1a2b.js.map', 'assets/index-3c4d.css.map' ])
  })
})

describe('anubisSourceMaps', () => {
  it('should build hidden maps, and only when building', () => {
    const plugin = anubisSourceMaps()

    expect(plugin.apply).toBe('build')
    const config = plugin.config
    expect(typeof config).toBe('function')
    if (typeof config === 'function') {
      expect(config.call({} as never, {}, { command: 'build', mode: 'production' })).toEqual({
        build: { sourcemap: 'hidden' },
      })
    }
  })
})
