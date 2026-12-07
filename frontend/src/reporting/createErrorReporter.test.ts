// Copyright © 2026 Jalapeno Labs

import type { Mock } from 'vitest'

// Core
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

// Utility
import ky, { HTTPError } from 'ky'

// Misc
import { MAX_REPORTS_PER_PAGE_LOAD, createErrorReporter, describeThrown } from './createErrorReporter'
// What this reporter posted from headless Chromium when a Vite build of it
// threw. The Rust narrative files the same recording, so the server reads
// exactly what this sends; see anubis/tests/reporting_flow.rs.
import recorded from '../../../anubis/tests/fixtures/reporting/thrown-error.json'

type Context = {
  fetchMock: Mock
  uninstall: () => void
}

/** Every body the reporter posted, parsed. */
function posted(fetchMock: Mock) {
  return fetchMock.mock.calls.map(([ url, init ]) => ({
    url: String(url),
    init: init as RequestInit,
    body: JSON.parse(String((init as RequestInit).body)),
  }))
}

/** An error with a stack shaped as Chrome writes one. */
function thrown(message: string, frame = 'https://app.example.com/assets/index-1a2b3c4d.js:1:20') {
  const error = new TypeError(message)
  error.stack = `TypeError: ${message}\n    at a (${frame})`
  return error
}

function rejection(reason: unknown) {
  return Object.assign(new Event('unhandledrejection'), { reason })
}

describe('createErrorReporter', () => {
  beforeEach<Context>((context) => {
    context.fetchMock = vi.fn(async () => new Response(null, { status: 202 }))
    vi.stubGlobal('fetch', context.fetchMock)
    window.history.replaceState(null, '', '/teams/7f0c/settings?token=secret#section')
    context.uninstall = () => undefined
  })

  afterEach<Context>((context) => {
    context.uninstall()
    vi.unstubAllGlobals()
  })

  it<Context>('should send an uncaught error with the page path and never its query', (context) => {
    const reporter = createErrorReporter({ version: '1.4.0' })
    context.uninstall = reporter.install()

    window.dispatchEvent(new ErrorEvent('error', { error: thrown('x is undefined'), message: 'x is undefined' }))

    const [ report ] = posted(context.fetchMock)
    expect(report.url).toBe('/reporting/errors')
    expect(report.init.keepalive).toBe(true)
    expect(report.init.method).toBe('POST')
    expect(report.body).toEqual({
      kind: 'error',
      message: 'TypeError: x is undefined',
      stack: 'TypeError: x is undefined\n    at a (https://app.example.com/assets/index-1a2b3c4d.js:1:20)',
      page: '/teams/7f0c/settings',
      version: '1.4.0',
    })
  })

  it<Context>('should send exactly what the server was recorded reading', (context) => {
    window.history.replaceState(null, '', `${recorded.page}?token=never-sent`)
    const reporter = createErrorReporter({ version: recorded.version })
    const error = new TypeError('Cannot read properties of undefined (reading \'length\')')
    error.stack = recorded.stack

    reporter.reportError(error, 'error')

    expect(posted(context.fetchMock)[0].body).toEqual(recorded)
  })

  it<Context>('should send a rejection nothing handled', (context) => {
    const reporter = createErrorReporter({ version: '1.4.0' })
    context.uninstall = reporter.install()

    window.dispatchEvent(rejection(thrown('the save failed')))
    window.dispatchEvent(rejection('a bare string'))

    const bodies = posted(context.fetchMock).map((report) => report.body)
    expect(bodies[0]).toMatchObject({ kind: 'rejection', message: 'TypeError: the save failed' })
    expect(bodies[1]).toMatchObject({ kind: 'rejection', message: 'a bare string' })
    expect(bodies[1].stack).toBeUndefined()
  })

  it<Context>('should send one fault once per page load, and stop at the limit', (context) => {
    const reporter = createErrorReporter({ version: '1.4.0' })

    for (let repeat = 0; repeat < 5; repeat += 1) {
      reporter.reportError(thrown('the same fault'), 'error')
    }
    // A render error is also thrown to window in development: one fault.
    reporter.reportError(thrown('the same fault'), 'render')
    expect(context.fetchMock).toHaveBeenCalledTimes(1)

    for (let distinct = 0; distinct < MAX_REPORTS_PER_PAGE_LOAD * 2; distinct += 1) {
      reporter.reportError(thrown(`fault ${distinct}`), 'error')
    }
    expect(context.fetchMock).toHaveBeenCalledTimes(MAX_REPORTS_PER_PAGE_LOAD)
  })

  it<Context>('should stop listening once uninstalled', (context) => {
    const reporter = createErrorReporter({ version: '1.4.0' })
    reporter.install()()

    window.dispatchEvent(new ErrorEvent('error', { error: thrown('after'), message: 'after' }))

    expect(context.fetchMock).not.toHaveBeenCalled()
  })

  it<Context>('should leave out what is the browser talking rather than the application', (context) => {
    const reporter = createErrorReporter({ version: '1.4.0' })

    reporter.reportError('Script error.', 'error')
    reporter.reportError(new Error('ResizeObserver loop completed with undelivered notifications.'), 'error')
    reporter.reportError(thrown('in an extension', 'chrome-extension://abcdef/content.js:4:2'), 'error')

    const firefox = new Error('also an extension')
    firefox.stack = 'run@moz-extension://1234/content.js:9:3\n'
    reporter.reportError(firefox, 'error')

    expect(context.fetchMock).not.toHaveBeenCalled()
  })

  it<Context>('should let the application leave out more', (context) => {
    const reporter = createErrorReporter({
      version: '1.4.0',
      ignore: (report) => report.message.includes('expected'),
    })

    reporter.reportError(new Error('an expected failure'), 'error')

    expect(context.fetchMock).not.toHaveBeenCalled()
  })

  it<Context>('should never throw when the report cannot be sent', async (context) => {
    context.fetchMock.mockRejectedValue(new TypeError('Failed to fetch'))
    const reporter = createErrorReporter({ version: '1.4.0' })

    expect(() => reporter.reportError(new Error('offline'), 'error')).not.toThrow()
    await Promise.resolve()
  })

  it<Context>('should send to the prefix the framework is mounted under', (context) => {
    const reporter = createErrorReporter({ version: '1.4.0', prefix: '/framework' })

    reporter.reportError(new Error('boom'), 'error')

    expect(posted(context.fetchMock)[0].url).toBe('/framework/reporting/errors')
  })
})

describe('the request hook', () => {
  beforeEach<Context>((context) => {
    context.fetchMock = vi.fn(async () => new Response(null, { status: 202 }))
    vi.stubGlobal('fetch', context.fetchMock)
    window.history.replaceState(null, '', '/dashboard')
  })

  afterEach(() => {
    vi.unstubAllGlobals()
  })

  /** A ky client answering every request with `status`, through the reporter's hooks. */
  function client(status: number, headers: Record<string, string> = {}) {
    const reporter = createErrorReporter({ version: '1.4.0' })
    const api = ky.create({
      prefix: 'http://localhost/',
      retry: 0,
      hooks: reporter.hooks,
      fetch: async () => new Response('{}', { status, headers }),
    })
    return { api, reporter }
  }

  it<Context>('should report a 5xx only the browser saw, by its route', async (context) => {
    const { api } = client(502)

    await expect(api.get('account/teams/42/things?page=2').json()).rejects.toThrow()

    const [ report ] = posted(context.fetchMock)
    expect(report.body).toEqual({
      kind: 'request',
      message: 'GET /account/teams/42/things answered 502',
      page: '/dashboard',
      version: '1.4.0',
      request: {
        method: 'GET',
        path: '/account/teams/42/things',
        status: 502,
      },
    })
  })

  it<Context>('should leave a 500 the application answered to the server, which reported it', async (context) => {
    const answered = client(500, { 'x-request-id': 'request-1' })
    await expect(answered.api.get('account/broken').json()).rejects.toThrow()
    expect(context.fetchMock).not.toHaveBeenCalled()

    const fromTheProxy = client(500)
    await expect(fromTheProxy.api.get('account/broken').json()).rejects.toThrow()
    expect(context.fetchMock).toHaveBeenCalledTimes(1)
  })

  it<Context>('should report a timeout the application answered, with its request id', async (context) => {
    const { api } = client(503, { 'x-request-id': 'request-2' })

    await expect(api.get('account/slow').json()).rejects.toThrow()

    expect(posted(context.fetchMock)[0].body.request).toEqual({
      method: 'GET',
      path: '/account/slow',
      status: 503,
      request_id: 'request-2',
    })
  })

  it<Context>('should never report the reporting routes themselves, or a 4xx', async (context) => {
    const unavailable = client(503)
    await expect(unavailable.api.post('reporting/user-reports').json()).rejects.toThrow()

    const notFound = client(404)
    await expect(notFound.api.get('account/missing').json()).rejects.toThrow()

    expect(context.fetchMock).not.toHaveBeenCalled()
  })

  it<Context>('should leave a rejected 5xx to the request report it already made', async (context) => {
    const { api, reporter } = client(502)

    const error = await api.get('account/broken').json().catch((failure: unknown) => failure)
    expect(error).toBeInstanceOf(HTTPError)
    reporter.reportError(error, 'rejection')

    expect(context.fetchMock).toHaveBeenCalledTimes(1)
    expect(posted(context.fetchMock)[0].body.kind).toBe('request')
  })
})

describe('describeThrown', () => {
  it('should read a message and stack from whatever was thrown', () => {
    expect(describeThrown(new RangeError('too far'))).toMatchObject({ message: 'RangeError: too far' })
    expect(describeThrown('plain')).toEqual({ message: 'plain' })
    expect(describeThrown({ code: 7 })).toEqual({ message: 'A non-error was thrown: {"code":7}' })

    const circular: Record<string, unknown> = {}
    circular.self = circular
    expect(describeThrown(circular)).toEqual({ message: 'A non-error was thrown: [object Object]' })
  })
})
