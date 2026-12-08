// Copyright © 2026 Jalapeno Labs

import type { BrowserErrorKind } from './createErrorReporter'

// Core
import { describe, expect, it } from 'vitest'

// Misc
import { isApplicationFault } from './verdict'
// The cases the server runs too (anubis::reporting::browser), so the two
// copies of every rule cannot drift.
import verdicts from '../../../anubis/tests/fixtures/reporting/verdicts.json'

type WireReport = {
  kind: string
  message: string
  stack?: string
  component_stack?: string
  page?: string
}

describe('isApplicationFault', () => {
  const options = { inlineScriptForbidden: verdicts.deployment.inline_script_forbidden }
  // The deployed build is the server's to know: the browser never sees it.
  const cases = verdicts.cases.filter((verdict) => !('server_only' in verdict && verdict.server_only))

  it.each(cases)('should agree with the server on $name', (verdict) => {
    const report = verdict.report as WireReport
    const isFault = isApplicationFault({
      kind: report.kind as BrowserErrorKind,
      message: report.message,
      stack: report.stack,
      componentStack: report.component_stack,
      page: report.page ?? '/',
    }, options)

    expect(isFault).toBe(verdict.filed)
  })

  it('should keep a frame at the page\'s path where inline script is allowed', () => {
    const report = {
      kind: 'error' as const,
      message: 'Error: boom',
      stack: 'Error: boom\n    at https://app.example.com/settings:12:5',
      page: '/settings',
    }

    expect(isApplicationFault(report, { inlineScriptForbidden: false })).toBe(true)
    expect(isApplicationFault(report, { inlineScriptForbidden: true })).toBe(false)
  })
})
