// Copyright © 2026 Jalapeno Labs

import type { Mock } from 'vitest'

// Core
import { Suspense } from 'react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

// Utility
import { render, screen } from '@testing-library/react'

// Misc
import { ErrorReportingBoundary } from './ErrorReportingBoundary'
import { createErrorReporter } from './createErrorReporter'

type Context = {
  fetchMock: Mock
  reload: Mock
}

/** What a browser throws for a chunk a deploy removed. */
function chunkFailure() {
  return new TypeError('Failed to fetch dynamically imported module: https://app.example.com/assets/Settings-BxR3kL9q.js')
}

/** Renders a lazy route whose chunk fails to load with `error`. */
function renderRoute(error: Error) {
  const reporter = createErrorReporter({ build: '1.4.0' })
  const Settings = reporter.lazyWithReload<object>(() => Promise.reject(error))
  render(
    <ErrorReportingBoundary reporter={reporter} fallback={<p>Something broke</p>}>
      <Suspense fallback={<p>Loading</p>}>
        <Settings />
      </Suspense>
    </ErrorReportingBoundary>,
  )
}

describe('lazyWithReload', () => {
  beforeEach<Context>((context) => {
    // React logs a caught render error to the console; these tests expect it.
    vi.spyOn(console, 'error').mockImplementation(() => undefined)
    context.fetchMock = vi.fn(async () => new Response(null, { status: 202 }))
    vi.stubGlobal('fetch', context.fetchMock)
    context.reload = vi.fn()
    vi.spyOn(window, 'location', 'get').mockReturnValue({ ...window.location, reload: context.reload })
    Object.defineProperty(navigator, 'onLine', { configurable: true, get: () => true })
    window.sessionStorage.clear()
  })

  afterEach(() => {
    vi.restoreAllMocks()
    vi.unstubAllGlobals()
    window.sessionStorage.clear()
  })

  it<Context>('should reload once onto the deployed build, reporting nothing', async (context) => {
    renderRoute(chunkFailure())

    await vi.waitFor(() => expect(context.reload).toHaveBeenCalledTimes(1))
    expect(screen.getByText('Loading')).toBeTruthy()
    expect(context.fetchMock).not.toHaveBeenCalled()
  })

  it<Context>('should report a chunk that fails again on a build that already reloaded', async (context) => {
    window.sessionStorage.setItem('anubis:reloaded-for-build:1.4.0', '1')

    renderRoute(chunkFailure())

    expect(await screen.findByText('Something broke')).toBeTruthy()
    expect(context.reload).not.toHaveBeenCalled()
    expect(context.fetchMock).toHaveBeenCalledTimes(1)
  })

  it<Context>('should show, and never report, a chunk that failed offline', async (context) => {
    Object.defineProperty(navigator, 'onLine', { configurable: true, get: () => false })

    renderRoute(chunkFailure())

    expect(await screen.findByText('Something broke')).toBeTruthy()
    expect(context.reload).not.toHaveBeenCalled()
    expect(context.fetchMock).not.toHaveBeenCalled()
  })

  it<Context>('should show, and never report, a chunk that failed where storage is blocked', async (context) => {
    // Where site data is blocked, even reading the storage throws.
    vi.spyOn(window, 'sessionStorage', 'get').mockImplementation(() => {
      throw new DOMException('The operation is insecure.', 'SecurityError')
    })

    renderRoute(chunkFailure())

    expect(await screen.findByText('Something broke')).toBeTruthy()
    expect(context.reload).not.toHaveBeenCalled()
    expect(context.fetchMock).not.toHaveBeenCalled()
  })

  it<Context>('should report any other failure to load, without reloading', async (context) => {
    renderRoute(new Error('the module threw while it was evaluated'))

    expect(await screen.findByText('Something broke')).toBeTruthy()
    expect(context.reload).not.toHaveBeenCalled()
    expect(context.fetchMock).toHaveBeenCalledTimes(1)
  })
})
