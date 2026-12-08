// Copyright © 2026 Jalapeno Labs

// Core
import { mkdir, mkdtemp, readFile, readdir, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

// Misc
import type { Plugin } from 'vite'

// Misc
import { anubisBuild, moveSourceMaps } from './vite'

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

/** Calls one of `plugin`'s hooks the way Vite does, whatever shape it has. */
async function call(plugin: Plugin, name: 'buildStart' | 'writeBundle' | 'closeBundle', ...args: unknown[]) {
  const hook = plugin[name] as unknown
  const handler = typeof hook === 'function'
    ? hook
    : (hook as { handler: (...args: unknown[]) => unknown }).handler
  return handler.call({} as never, ...args)
}

/** `plugin`, resolved against a Vite root of `root`. */
function resolved(plugin: Plugin, root: string) {
  const hook = plugin.configResolved as (config: unknown) => void
  hook.call({} as never, { root, build: { outDir: 'dist' }, logger: { info() {} }})
  return plugin
}

describe('anubisBuild', () => {
  beforeEach<Context>(async (context) => {
    context.scratch = await mkdtemp(join(tmpdir(), 'anubis-build-'))
  })

  afterEach<Context>(async (context) => {
    await rm(context.scratch, { recursive: true, force: true })
  })

  it('should build hidden maps and name the build, and only when building', () => {
    const plugin = anubisBuild({ build: '1.4.0' })

    expect(plugin.apply).toBe('build')
    const config = plugin.config
    expect(typeof config).toBe('function')
    if (typeof config === 'function') {
      const resolvedConfig = config.call({} as never, {}, { command: 'build', mode: 'production' }) as {
        build: unknown
        define: Record<string, string>
      }
      expect(resolvedConfig.build).toEqual({ sourcemap: 'hidden' })
      expect(JSON.parse(resolvedConfig.define['import.meta.env.ANUBIS_BUILD'])).toMatch(/^1\.4\.0\+[0-9a-z]+$/)
    }
  })

  it('should name two builds of one release apart', () => {
    vi.useFakeTimers()
    try {
      const first = anubisBuild({ build: '1.4.0' })
      vi.advanceTimersByTime(1_000)
      const second = anubisBuild({ build: '1.4.0' })
      const define = (plugin: Plugin) => {
        const config = plugin.config as (...args: unknown[]) => { define: Record<string, string> }
        return config.call({} as never, {}, { command: 'build', mode: 'production' }).define
      }

      expect(define(first)).not.toEqual(define(second))
    }
    finally {
      vi.useRealTimers()
    }
  })

  it<Context>('should write the build beside the maps, where the server reads it', async (context) => {
    const dist = join(context.scratch, 'dist')
    await mkdir(join(dist, 'assets'), { recursive: true })
    await writeFile(join(dist, 'assets', 'index-1a2b.js'), 'throw 1')
    await writeFile(join(dist, 'assets', 'index-1a2b.js.map'), '{}')
    const plugin = resolved(anubisBuild({ build: '1.4.0' }), context.scratch)

    await call(plugin, 'writeBundle', { dir: dist })
    await call(plugin, 'closeBundle')

    const maps = join(context.scratch, 'sourcemaps')
    expect(await filesUnder(maps)).toEqual([ 'assets/index-1a2b.js.map', 'build.txt' ])
    expect(await readFile(join(maps, 'build.txt'), 'utf8')).toMatch(/^1\.4\.0\+[0-9a-z]+\n$/)
  })

  it<Context>('should fail the build when something writes a map back where it is served', async (context) => {
    const dist = join(context.scratch, 'dist')
    await mkdir(join(dist, 'assets'), { recursive: true })
    const plugin = resolved(anubisBuild({ build: '1.4.0' }), context.scratch)
    await call(plugin, 'writeBundle', { dir: dist })

    // A later plugin, after this one moved the maps.
    await writeFile(join(dist, 'assets', 'vendor-5e6f.js.map'), '{}')

    await expect(call(plugin, 'closeBundle')).rejects.toThrow('vendor-5e6f.js.map')
  })
})
