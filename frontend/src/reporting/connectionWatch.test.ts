// Copyright © 2026 Jalapeno Labs

import type { UnansweredRequest } from './connectionWatch'

// Core
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

// Misc
import { CONNECTION_HOLD, LONG_ABSENCE, createConnectionWatch } from './connectionWatch'

/** Far enough from a lifecycle event that the event itself explains nothing. */
const LIFECYCLE_GAP = 3_000

/**
 * A page and its two clocks, driven by hand. `monotonic` moves only when the
 * page runs or is stopped; the wall clock also moves while the machine sleeps.
 */
function page() {
  let monotonic = 0
  const sent: UnansweredRequest[][] = []
  const watch = createConnectionWatch({
    send: (requests) => sent.push(requests),
    clock: { monotonic: () => monotonic, wall: () => Date.now() },
  })
  const uninstall = watch.install(window)

  return {
    sent,
    watch,
    uninstall,
    /** Time passes with the page running: every timer fires on time. */
    pass(milliseconds: number) {
      for (let elapsed = 0; elapsed < milliseconds; elapsed += 250) {
        monotonic += 250
        vi.advanceTimersByTime(250)
      }
    },
    /** The page is stopped: both clocks move, and nothing fires until it runs. */
    stop(milliseconds: number) {
      monotonic += milliseconds
      vi.setSystemTime(Date.now() + milliseconds)
    },
    /** The machine sleeps: the calendar moves, and the monotonic clock does not. */
    sleep(milliseconds: number) {
      vi.setSystemTime(Date.now() + milliseconds)
    },
    /** A request sent now that fails `after` milliseconds later, for `why`. */
    fail(path: string, why: UnansweredRequest['why'], after = 0, method = 'GET') {
      const sentAt = watch.sentNow()
      this.pass(after)
      watch.record({ method, path, why }, sentAt)
    },
  }
}

function setVisibility(state: 'visible' | 'hidden') {
  Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => state })
  document.dispatchEvent(new Event('visibilitychange'))
}

function setOnline(isOnline: boolean) {
  Object.defineProperty(navigator, 'onLine', { configurable: true, get: () => isOnline })
}

type Context = {
  page: ReturnType<typeof page>
}

describe('createConnectionWatch', () => {
  beforeEach<Context>((context) => {
    vi.useFakeTimers({ toFake: [ 'setTimeout', 'clearTimeout', 'setInterval', 'clearInterval', 'Date' ]})
    setOnline(true)
    setVisibility('visible')
    context.page = page()
  })

  afterEach<Context>((context) => {
    context.page.uninstall()
    setVisibility('visible')
    setOnline(true)
    vi.useRealTimers()
  })

  it<Context>('should report a failure alone, once its window closes', ({ page }) => {
    page.fail('/account/teams', 'network')
    page.pass(CONNECTION_HOLD - 250)
    expect(page.sent).toEqual([])

    page.pass(250)

    expect(page.sent).toEqual([[{ method: 'GET', path: '/account/teams', route: undefined, why: 'network' }]])
  })

  it<Context>('should report failures in one window together, once', ({ page }) => {
    page.fail('/a', 'network')
    page.pass(1_500)
    page.fail('/b', 'network')
    page.pass(1_500)
    page.fail('/c', 'timeout', 0)
    page.pass(CONNECTION_HOLD)

    expect(page.sent).toHaveLength(1)
    expect(page.sent[0].map((request) => request.path)).toEqual([ '/a', '/b', '/c' ])
  })

  it<Context>('should leave out a connection the leaving page abandoned, and decide at once', ({ page }) => {
    page.fail('/account/teams', 'network')
    page.pass(500)
    window.dispatchEvent(new Event('pagehide'))

    expect(page.sent).toEqual([])
    page.pass(CONNECTION_HOLD)
    expect(page.sent).toEqual([])
  })

  it<Context>('should decide when the window closes, so an event after the failure counts', ({ page }) => {
    // Firefox reports an abandoned request before the event that explains it.
    page.fail('/account/teams', 'network')
    page.pass(1_000)
    window.dispatchEvent(new Event('offline'))
    page.pass(CONNECTION_HOLD)

    expect(page.sent).toEqual([])
  })

  it<Context>('should report a lost connection far from any lifecycle event', ({ page }) => {
    window.dispatchEvent(new Event('online'))
    page.pass(10_000)

    page.fail('/account/teams', 'network')
    page.pass(CONNECTION_HOLD)

    expect(page.sent).toHaveLength(1)
  })

  it<Context>('should report nothing while the browser says it is offline', ({ page }) => {
    setOnline(false)
    page.fail('/account/teams', 'network')
    page.pass(CONNECTION_HOLD)

    setOnline(true)
    page.fail('/account/teams', 'network')
    setOnline(false)
    page.pass(CONNECTION_HOLD)

    expect(page.sent).toEqual([])
  })

  it<Context>('should leave out a timeout whose wait saw the tab hidden, but not a lost connection', ({ page }) => {
    const sentAt = page.watch.sentNow()
    page.pass(3_000)
    setVisibility('hidden')
    page.pass(20_000)
    setVisibility('visible')
    page.pass(4_000)
    page.watch.record({ method: 'GET', path: '/slow', why: 'timeout' }, sentAt)
    page.watch.record({ method: 'GET', path: '/dropped', why: 'network' }, sentAt)
    page.pass(CONNECTION_HOLD)

    expect(page.sent.flat().map((request) => request.path)).toEqual([ '/dropped' ])
  })

  it<Context>('should leave out a timeout whose wait saw the page stopped, but not a lost connection', ({ page }) => {
    const sentAt = page.watch.sentNow()
    page.pass(2_000)
    // A debugger, a sandbox scanning a link: every overdue timer then fires at once.
    page.stop(30_000)
    page.watch.record({ method: 'GET', path: '/slow', why: 'timeout' }, sentAt)
    page.watch.record({ method: 'GET', path: '/dropped', why: 'network' }, sentAt)
    page.pass(CONNECTION_HOLD)

    expect(page.sent.flat().map((request) => request.path)).toEqual([ '/dropped' ])
  })

  it<Context>('should report a timeout the tab waited out in front, running', ({ page }) => {
    page.fail('/slow', 'timeout', 25_000)
    page.pass(CONNECTION_HOLD)

    expect(page.sent.flat().map((request) => request.path)).toEqual([ '/slow' ])
  })

  it<Context>('should leave out reads sent as a tab comes back from a long absence', ({ page }) => {
    setVisibility('hidden')
    page.pass(LONG_ABSENCE)
    setVisibility('visible')

    page.fail('/account/teams', 'network', 0, 'GET')
    page.fail('/account/teams', 'network', 0, 'POST')
    page.pass(3_000)
    // Sent later, by a person pressing a button: nothing else would report it.
    page.fail('/account/notifications', 'network', 0, 'GET')
    page.pass(CONNECTION_HOLD)

    expect(page.sent.flat().map((request) => `${request.method} ${request.path}`)).toEqual([
      'POST /account/teams',
      'GET /account/notifications',
    ])
  })

  it<Context>('should measure the absence on the calendar, which a sleeping machine still advances', ({ page }) => {
    setVisibility('hidden')
    // Far from the hiding, which would explain the failure on its own.
    page.pass(LIFECYCLE_GAP)
    page.sleep(LONG_ABSENCE)
    setVisibility('visible')

    page.fail('/account/teams', 'network')
    page.pass(CONNECTION_HOLD)

    expect(page.sent).toEqual([])
  })

  it<Context>('should treat a short absence as no absence', ({ page }) => {
    setVisibility('hidden')
    page.pass(60_000)
    setVisibility('visible')
    page.pass(LIFECYCLE_GAP)

    page.fail('/account/teams', 'network')
    page.pass(CONNECTION_HOLD)

    expect(page.sent).toHaveLength(1)
  })
})
