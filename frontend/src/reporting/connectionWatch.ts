// Copyright © 2026 Jalapeno Labs

/** Why a request got no answer: ky's `NetworkError`, or its `TimeoutError`. */
export type NoAnswer = 'network' | 'timeout'

/** One request that got no answer, as a report names it. */
export type UnansweredRequest = {
  method: string
  /** Its path, and its query masked but for the kept parameters. */
  path: string
  /** The route pattern the application named for it, when one matched. */
  route?: string
  why: NoAnswer
}

/** When a request was sent, on both clocks; see `Clock`. */
export type SentAt = {
  monotonic: number
  wall: number
}

/**
 * The two clocks the watch reads. `monotonic` never jumps, and stops while a
 * page is stopped; `wall` is the calendar, which keeps counting through a
 * sleeping machine. A test hands in its own.
 */
export type Clock = {
  monotonic: () => number
  wall: () => number
}

/** How long a failure is held before it is decided, so its neighbours join it. */
export const CONNECTION_HOLD = 2_000

/** How near a page lifecycle event a lost connection is the event's doing. */
export const LIFECYCLE_MARGIN = 2_000

/** How long a tab is hidden before showing it again re-requests everything. */
export const LONG_ABSENCE = 5 * 60_000

/** How soon after such a showing a read is the network catching up, not failing. */
export const SHOWN_GRACE = 2_000

/** How often the heartbeat checks the page is running. */
const HEARTBEAT = 1_000

/** How late a beat is when the page was stopped rather than busy. */
const LATE_BEAT = 5_000

/** Longest a window of held failures stays open, however many keep arriving. */
const LONGEST_HOLD = 10_000

/** How long the watch remembers what the page went through. */
const MEMORY = 10 * 60_000

/** Most requests one report names. The server lists eight. */
const MAX_REPORTED = 50

type Failure = UnansweredRequest & {
  sentAt: number
  failedAt: number
}

/** A span of the monotonic clock, from `start` to `end`. */
type Span = [ start: number, end: number ]

/**
 * Decides which requests that never got an answer are worth reporting, and
 * reports them together.
 *
 * Neither side can see such a request otherwise: the server never answered,
 * so it filed nothing. But most of them are the page's life, not a fault, so
 * a failure is held for `CONNECTION_HOLD` and decided when that window
 * closes, with everything the page went through meanwhile:
 *
 * - **One dropped connection is one report.** Failures in one window are sent
 *   together, and the server files two or more as one lost connection.
 * - **The page's lifecycle.** A lost connection within `LIFECYCLE_MARGIN` of
 *   `pagehide`, `beforeunload`, the tab being hidden, or going offline or
 *   online is not reported. Firefox reports a request a leaving page abandoned
 *   as a network error, sometimes before `pagehide`, which is why the window
 *   decides and not the failure. Nothing is reported while the browser says
 *   it is offline.
 * - **A timeout counts only if the tab was in front and running for its whole
 *   wait.** A hidden tab does not keep its timers, and a page that was
 *   stopped (a debugger, a sandbox scanning a link, a suspended machine) fires
 *   every overdue timer at once when it runs again, so a timeout whose wait
 *   saw a lifecycle event, a hidden tab, or a heartbeat more than five
 *   seconds late is left out. A lost connection is still reported in both
 *   cases.
 * - **A tab shown after a long absence.** One hidden for `LONG_ABSENCE` or
 *   more re-requests everything the moment it is shown, often before the
 *   network under it is back, so a read sent within `SHOWN_GRACE` of the
 *   showing is not reported, however it fails. The absence is measured on the
 *   wall clock, which a sleeping machine still advances, and a request is
 *   judged by when it was sent. Writes, and anything sent later, are still
 *   reported, because nothing else would.
 */
export function createConnectionWatch(options: {
  send: (requests: UnansweredRequest[]) => void
  clock?: Clock
}) {
  const clock: Clock = options.clock ?? {
    monotonic: () => performance.now(),
    wall: () => Date.now(),
  }

  const lifecycle: number[] = []
  const hiddenSpans: Span[] = []
  const stalls: Span[] = []
  let hiddenSince: SentAt | null = null
  let shownAfterAbsenceAt: number | null = null
  let isOffline = () => false

  let held: Failure[] = []
  let windowOpenedAt: number | null = null
  let closing: ReturnType<typeof setTimeout> | undefined

  /** Forgets what is too old to judge any request still waiting. */
  function forget(now: number) {
    const horizon = now - MEMORY
    while (lifecycle.length && lifecycle[0] < horizon) {
      lifecycle.shift()
    }
    for (const spans of [ hiddenSpans, stalls ]) {
      while (spans.length && spans[0][1] < horizon) {
        spans.shift()
      }
    }
  }

  /** Holds a request that got no answer, to be decided when the window closes. */
  function record(request: UnansweredRequest, sent: SentAt | undefined) {
    const now = clock.monotonic()
    if (isOffline()) {
      console.debug('Anubis error reporter left out a request that failed while offline', request.path)
      return
    }

    held.push({
      ...request,
      sentAt: sent?.monotonic ?? now,
      failedAt: now,
    })

    // Every failure is held for the full window, so the window closes a hold
    // after the latest one, but never later than its longest.
    windowOpenedAt ??= now
    clearTimeout(closing)
    const wait = Math.min(CONNECTION_HOLD, windowOpenedAt + LONGEST_HOLD - now)
    closing = setTimeout(decide, Math.max(0, wait))
  }

  /** Reports what the window held that the page's life does not explain. */
  function decide() {
    clearTimeout(closing)
    closing = undefined
    windowOpenedAt = null
    const failures = held
    held = []
    if (!failures.length) {
      return
    }
    if (isOffline()) {
      console.debug('Anubis error reporter left out requests that failed as the browser went offline')
      return
    }

    forget(clock.monotonic())
    const reported: UnansweredRequest[] = []
    for (const failure of failures) {
      if (!isFault(failure)) {
        continue
      }
      reported.push({
        method: failure.method,
        path: failure.path,
        route: failure.route,
        why: failure.why,
      })
    }
    if (!reported.length) {
      console.debug('Anubis error reporter left out requests the page\'s life explains', failures.length)
      return
    }
    options.send(reported.slice(0, MAX_REPORTED))
  }

  function isFault(failure: Failure) {
    const isReadAfterAbsence = failure.method === 'GET'
      && shownAfterAbsenceAt !== null
      && failure.sentAt >= shownAfterAbsenceAt
      && failure.sentAt - shownAfterAbsenceAt <= SHOWN_GRACE
    if (isReadAfterAbsence) {
      return false
    }

    if (failure.why === 'network') {
      return !lifecycle.some((at) => Math.abs(at - failure.failedAt) <= LIFECYCLE_MARGIN)
    }

    const duringWait = ([ start, end ]: Span) => start <= failure.failedAt && end >= failure.sentAt
    if (lifecycle.some((at) => at >= failure.sentAt && at <= failure.failedAt)) {
      return false
    }
    if (hiddenSince && hiddenSince.monotonic <= failure.failedAt) {
      return false
    }
    return !hiddenSpans.some(duringWait) && !stalls.some(duringWait)
  }

  /**
   * Starts listening to `target`'s lifecycle, and the heartbeat, until the
   * returned function is called.
   */
  function install(target: Window = window) {
    const { document, navigator } = target
    isOffline = () => navigator.onLine === false
    if (document.visibilityState === 'hidden') {
      hiddenSince = { monotonic: clock.monotonic(), wall: clock.wall() }
    }

    function noteLifecycle() {
      lifecycle.push(clock.monotonic())
    }
    function onPageHide() {
      noteLifecycle()
      // The page is going: decide now, while a report can still leave with it.
      decide()
    }
    function onVisibilityChange() {
      const now = clock.monotonic()
      if (document.visibilityState === 'hidden') {
        noteLifecycle()
        hiddenSince = { monotonic: now, wall: clock.wall() }
        return
      }
      if (!hiddenSince) {
        return
      }
      hiddenSpans.push([ hiddenSince.monotonic, now ])
      if (clock.wall() - hiddenSince.wall >= LONG_ABSENCE) {
        shownAfterAbsenceAt = now
      }
      hiddenSince = null
    }

    let lastBeat = clock.monotonic()
    const heartbeat = setInterval(() => {
      const now = clock.monotonic()
      if (now - lastBeat > HEARTBEAT + LATE_BEAT) {
        stalls.push([ lastBeat, now ])
      }
      lastBeat = now
    }, HEARTBEAT)

    const listeners: [ EventTarget, string, () => void ][] = [
      [ target, 'pagehide', onPageHide ],
      [ target, 'beforeunload', noteLifecycle ],
      [ target, 'offline', noteLifecycle ],
      [ target, 'online', noteLifecycle ],
      [ document, 'visibilitychange', onVisibilityChange ],
    ]
    for (const [ source, event, listener ] of listeners) {
      source.addEventListener(event, listener)
    }
    return () => {
      clearInterval(heartbeat)
      for (const [ source, event, listener ] of listeners) {
        source.removeEventListener(event, listener)
      }
    }
  }

  /** When a request is sent, on both clocks, for `record` to judge it by. */
  function sentNow(): SentAt {
    return { monotonic: clock.monotonic(), wall: clock.wall() }
  }

  return { record, decide, install, sentNow } as const
}

export type ConnectionWatch = ReturnType<typeof createConnectionWatch>
