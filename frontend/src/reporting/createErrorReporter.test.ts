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

  it<Context>('should send an uncaught error with its page, every query value masked', (context) => {
    const reporter = createErrorReporter({ build: '1.4.0' })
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
      page: '/teams/7f0c/settings?token=[redacted]',
      build: '1.4.0',
    })
  })

  it<Context>('should keep the values of the parameters the application navigates with', (context) => {
    window.history.replaceState(null, '', '/settings?tab=security&reset_token=abc&next=%2Fteams')
    const reporter = createErrorReporter({ build: '1.4.0', keptQueryParameters: [ 'tab', 'next' ]})

    reporter.reportError(new Error('boom'), 'error')

    expect(posted(context.fetchMock)[0].body.page).toBe('/settings?tab=security&reset_token=[redacted]&next=%2Fteams')
  })

  it<Context>('should send exactly what the server was recorded reading', (context) => {
    window.history.replaceState(null, '', `${recorded.page}#never-sent`)
    const reporter = createErrorReporter({ build: recorded.build })
    const error = new TypeError('Cannot read properties of undefined (reading \'length\')')
    error.stack = recorded.stack

    reporter.reportError(error, 'error')

    expect(posted(context.fetchMock)[0].body).toEqual(recorded)
  })

  it<Context>('should send a rejection nothing handled', (context) => {
    const reporter = createErrorReporter({ build: '1.4.0' })
    context.uninstall = reporter.install()

    window.dispatchEvent(rejection(thrown('the save failed')))
    window.dispatchEvent(rejection('a bare string'))

    const bodies = posted(context.fetchMock).map((report) => report.body)
    expect(bodies[0]).toMatchObject({ kind: 'rejection', message: 'TypeError: the save failed' })
    expect(bodies[1]).toMatchObject({ kind: 'rejection', message: 'a bare string' })
    expect(bodies[1].stack).toBeUndefined()
  })

  it<Context>('should send one fault once per page load, and stop at the limit', (context) => {
    const reporter = createErrorReporter({ build: '1.4.0' })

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
    const reporter = createErrorReporter({ build: '1.4.0' })
    reporter.install()()

    window.dispatchEvent(new ErrorEvent('error', { error: thrown('after'), message: 'after' }))

    expect(context.fetchMock).not.toHaveBeenCalled()
  })

  it<Context>('should leave out a refusal the page forgot to catch', async (context) => {
    const reporter = createErrorReporter({ build: '1.4.0' })
    const api = ky.create({
      prefix: 'http://localhost/',
      retry: 0,
      fetch: async () => new Response('{}', { status: 404 }),
    })
    const refusal = await api.get('account/teams/42').json().catch((failure: unknown) => failure)
    expect(refusal).toBeInstanceOf(HTTPError)

    reporter.reportError(refusal, 'rejection')
    // As a stale bundle would describe it, without the instance to go by.
    reporter.reportError(String(refusal), 'rejection')

    expect(context.fetchMock).not.toHaveBeenCalled()
  })

  it<Context>('should leave out what is the browser talking rather than the application', (context) => {
    const reporter = createErrorReporter({ build: '1.4.0' })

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
      build: '1.4.0',
      ignore: (report) => report.message.includes('expected'),
    })

    reporter.reportError(new Error('an expected failure'), 'error')

    expect(context.fetchMock).not.toHaveBeenCalled()
  })

  it<Context>('should never send a URL\'s query, from a message or a stack', (context) => {
    const reporter = createErrorReporter({ build: '1.4.0' })
    const error = new TypeError('Failed to read GET http://localhost/oauth/callback?code=abc&state=xyz')

    reporter.reportError(error, 'rejection')
    reporter.reportError(thrown('boom', 'https://app.example.com/assets/index-1a2b3c4d.js?v=3:4:34'), 'error')

    const [ rejected, thrownReport ] = posted(context.fetchMock).map((report) => report.body)
    expect(rejected.message).toContain('GET http://localhost/oauth/callback')
    expect(JSON.stringify(rejected)).not.toContain('code=abc')
    expect(thrownReport.stack).toContain('https://app.example.com/assets/index-1a2b3c4d.js:4:34')
  })

  it<Context>('should still file a timeout a plain fetch met, which no request hook saw', (context) => {
    const reporter = createErrorReporter({ build: '1.4.0' })

    reporter.reportError(new DOMException('signal timed out', 'TimeoutError'), 'rejection')

    expect(posted(context.fetchMock)[0].body.message).toBe('TimeoutError: signal timed out')
  })

  it<Context>('should drop the query of a path an application names itself', (context) => {
    const reporter = createErrorReporter({ build: '1.4.0' })

    reporter.reportError(new Error('GET /api/invitations/lookup?claim=abc failed'), 'error')

    expect(posted(context.fetchMock)[0].body.message).toBe('Error: GET /api/invitations/lookup failed')
  })

  it<Context>('should never cut a character in half, which would make the report unreadable', (context) => {
    const reporter = createErrorReporter({ build: '1.4.0' })
    // 'Error: ' and 1,992 more units put an emoji's two halves either side of the cut.
    reporter.reportError(new Error(`${'x'.repeat(1_992)}${'\u{1F600}'.repeat(5)}`), 'error')

    const { message } = posted(context.fetchMock)[0].body
    expect(message).toHaveLength(2_000)
    expect(message.endsWith('\uFFFD')).toBe(true)
  })

  it<Context>('should keep a failing page callback out of the application\'s requests', async (context) => {
    const reporter = createErrorReporter({
      build: '1.4.0',
      page: () => {
        throw new TypeError('the router is not ready')
      },
    })
    const api = ky.create({
      prefix: 'http://localhost/',
      retry: 0,
      hooks: reporter.hooks,
      fetch: async () => new Response('{}', { status: 502 }),
    })

    const error = await api.get('account/teams').json().catch((failure: unknown) => failure)

    expect(error).toBeInstanceOf(HTTPError)
    expect(() => reporter.reportError(new Error('boom'), 'error')).not.toThrow()
    expect(context.fetchMock).not.toHaveBeenCalled()
  })

  it<Context>('should keep a huge thrown value small enough to leave the page', (context) => {
    const reporter = createErrorReporter({ build: '1.4.0' })

    reporter.reportError({ snapshot: 'x'.repeat(200_000) }, 'rejection')

    const [ report ] = posted(context.fetchMock)
    expect(report.body.message.length).toBeLessThanOrEqual(2_000)
    expect(String(report.init.body).length).toBeLessThan(64 * 1024)
  })

  it<Context>('should never throw when the report cannot be sent', async (context) => {
    context.fetchMock.mockRejectedValue(new TypeError('Failed to fetch'))
    const reporter = createErrorReporter({ build: '1.4.0' })

    expect(() => reporter.reportError(new Error('offline'), 'error')).not.toThrow()
    await Promise.resolve()
  })

  it<Context>('should send to the prefix the framework is mounted under', (context) => {
    const reporter = createErrorReporter({ build: '1.4.0', prefix: '/framework' })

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
    const reporter = createErrorReporter({ build: '1.4.0' })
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
      build: '1.4.0',
      request: {
        method: 'GET',
        path: '/account/teams/42/things?page=[redacted]',
        status: 502,
      },
    })
  })

  it<Context>('should file a failed request by the route the application named', async (context) => {
    const reporter = createErrorReporter({ build: '1.4.0', routes: [ '/contests/:slug', '/contests/:slug/entries' ]})
    const api = ky.create({
      prefix: 'http://localhost/',
      retry: 0,
      hooks: reporter.hooks,
      fetch: async () => new Response('{}', { status: 504 }),
    })

    await expect(api.get('contests/spring-open/entries').json()).rejects.toThrow()

    expect(posted(context.fetchMock)[0].body.request).toEqual({
      method: 'GET',
      path: '/contests/spring-open/entries',
      route: '/contests/:slug/entries',
      status: 504,
    })
  })

  it<Context>('should leave every 5xx the application answered to its server', async (context) => {
    // A 500 its server reported, and a 503 it answered on purpose (billing
    // switched off, load shed): both carry the application's request id.
    for (const status of [ 500, 503 ]) {
      const answered = client(status, { 'x-request-id': `request-${status}` })
      await expect(answered.api.get('account/broken').json()).rejects.toThrow()
    }
    expect(context.fetchMock).not.toHaveBeenCalled()

    const fromTheProxy = client(500)
    await expect(fromTheProxy.api.get('account/broken').json()).rejects.toThrow()
    expect(context.fetchMock).toHaveBeenCalledTimes(1)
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

describe('requests that never got an answer', () => {
  beforeEach<Context>((context) => {
    vi.useFakeTimers({ toFake: [ 'setTimeout', 'clearTimeout', 'setInterval', 'clearInterval', 'Date', 'performance' ]})
    context.fetchMock = vi.fn(async () => new Response(null, { status: 202 }))
    vi.stubGlobal('fetch', context.fetchMock)
    window.history.replaceState(null, '', '/dashboard')
  })

  afterEach(() => {
    vi.useRealTimers()
    vi.unstubAllGlobals()
  })

  /** A ky client, through the reporter's hooks, whose every request meets `fetch`. */
  function client(fetch: () => Promise<Response>, timeout = 25_000) {
    const reporter = createErrorReporter({ build: '1.4.0', routes: [ '/contests/:slug' ]})
    const api = ky.create({ prefix: 'http://localhost/', retry: 0, timeout, hooks: reporter.hooks, fetch })
    return { api, reporter }
  }

  it<Context>('should report a lost connection by its route once its window closes', async (context) => {
    const { api, reporter } = client(async () => {
      throw new TypeError('Failed to fetch')
    })

    const error = await api.get('contests/spring-open?tab=all').json().catch((failure: unknown) => failure)
    // The rejection nothing caught is the watch's to decide on, not a fault of its own.
    reporter.reportError(error, 'rejection')
    expect(context.fetchMock).not.toHaveBeenCalled()

    await vi.advanceTimersByTimeAsync(2_000)

    expect(posted(context.fetchMock).map((report) => report.body)).toEqual([{
      kind: 'connection',
      message: 'GET /contests/spring-open got no answer',
      page: '/dashboard',
      build: '1.4.0',
      unanswered: [{
        method: 'GET',
        path: '/contests/spring-open?tab=[redacted]',
        route: '/contests/:slug',
        why: 'network',
      }],
    }])
  })

  it<Context>('should report a timeout, judged from when the request was sent', async (context) => {
    const { api } = client(() => new Promise<Response>(() => {}), 25_000)

    const failed = api.get('account/slow').json().catch((failure: unknown) => failure)
    await vi.advanceTimersByTimeAsync(25_000)
    await failed
    await vi.advanceTimersByTimeAsync(2_000)

    const [ report ] = posted(context.fetchMock)
    expect(report.body.unanswered).toEqual([{ method: 'GET', path: '/account/slow', why: 'timeout' }])
  })

  it<Context>('should send requests that failed together as one report', async (context) => {
    const { api } = client(async () => {
      throw new TypeError('Failed to fetch')
    })

    await Promise.all([ 'account/a', 'account/b', 'account/c' ].map((path) => api.get(path).json().catch(() => null)))
    await vi.advanceTimersByTimeAsync(2_000)

    expect(context.fetchMock).toHaveBeenCalledTimes(1)
    expect(posted(context.fetchMock)[0].body.unanswered).toHaveLength(3)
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
