// Copyright © 2026 Jalapeno Labs

import type { ErrorReporter } from './createErrorReporter'

// Core
import { afterEach, describe, expect, it, vi } from 'vitest'

// Utility
import { render, screen } from '@testing-library/react'
import userEvent from '@testing-library/user-event'

// Misc
import { ErrorReportingBoundary } from './ErrorReportingBoundary'

function Exploding(): never {
  throw new Error('the page fell over')
}

/** A reporter that remembers what it was handed. */
function recordingReporter() {
  const reportError = vi.fn()
  const reporter: ErrorReporter = {
    install: () => () => undefined,
    reportError,
    reportResponse: vi.fn(),
    hooks: { init: [], afterResponse: [], beforeError: []},
    lazyWithReload: vi.fn() as unknown as ErrorReporter['lazyWithReload'],
  }
  return { reporter, reportError }
}

describe('ErrorReportingBoundary', () => {
  afterEach(() => {
    vi.restoreAllMocks()
  })

  it('should report a failed render with its component stack and show the fallback', () => {
    // React logs a caught render error to the console; the test expects it.
    vi.spyOn(console, 'error').mockImplementation(() => undefined)
    const { reporter, reportError } = recordingReporter()

    render(<ErrorReportingBoundary reporter={reporter} fallback={<p>Something went wrong</p>}>
      <Exploding />
    </ErrorReportingBoundary>)

    expect(screen.getByText('Something went wrong')).toBeTruthy()
    expect(reportError).toHaveBeenCalledTimes(1)
    const [ error, kind, componentStack ] = reportError.mock.calls[0]
    expect(String(error)).toBe('Error: the page fell over')
    expect(kind).toBe('render')
    expect(componentStack).toContain('Exploding')
  })

  it('should hand a function fallback the error and a way to try again', async () => {
    vi.spyOn(console, 'error').mockImplementation(() => undefined)
    const { reporter } = recordingReporter()
    let shouldExplode = true

    function Flaky() {
      if (shouldExplode) {
        throw new Error('once')
      }
      return <p>Recovered</p>
    }

    render(<ErrorReportingBoundary
      reporter={reporter}
      fallback={(error, reset) => <button type='button' onClick={() => {
        shouldExplode = false
        reset()
      }}>{error.message}</button>}
    >
      <Flaky />
    </ErrorReportingBoundary>)

    await userEvent.click(screen.getByRole('button', { name: 'once' }))

    expect(screen.getByText('Recovered')).toBeTruthy()
  })
})
