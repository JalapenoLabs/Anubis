// Copyright © 2026 Jalapeno Labs

import type { AfterResponseState, BeforeErrorState, Hooks, Options } from 'ky'
import type { SentAt, UnansweredRequest } from './connectionWatch'

// Utility
import { isNetworkError, isTimeoutError } from 'ky'
import { createConnectionWatch } from './connectionWatch'
import { createLazyWithReload } from './lazyWithReload'
import { maskQuery, routeOf } from './locations'
import { isApplicationFault } from './verdict'

/** What failed in the browser, which the server turns into a report's kind. */
export type BrowserErrorKind = 'error' | 'rejection' | 'render' | 'request' | 'connection'

/** The request a `request` report is about. */
export type FailedRequest = {
  method: string
  /** Its path, and its query masked but for the kept parameters. */
  path: string
  /** The route pattern the application named for it, when one matched. */
  route?: string
  status: number
}

/** One fault, as the reporter sends it to `POST /reporting/errors`. */
export type BrowserErrorReport = {
  kind: BrowserErrorKind
  message: string
  stack?: string
  /** For a render, React's component stack. */
  componentStack?: string
  /** The page's path, and its query masked but for the kept parameters. */
  page: string
  build: string
  request?: FailedRequest
  /** For a `connection` report, every request that got no answer. */
  unanswered?: UnansweredRequest[]
}

export type ErrorReporterOptions = {
  /**
   * The build the bundle was stamped with, as `anubisBuild()` defines it in
   * `import.meta.env.ANUBIS_BUILD`. The server compares it with the build it
   * serves, and the issue names both.
   */
  build: string
  /** Path or URL the framework routes are mounted under. Defaults to same-origin. */
  prefix?: string
  /**
   * The page a report is about. Defaults to the location's path and query,
   * and the query is masked either way.
   */
  page?: () => string
  /**
   * The query parameters whose values a report keeps: the ones the
   * application navigates with, such as a tab or a filter, which reproduce a
   * fault. Every other value is masked before it leaves. Give the server's
   * intake the same list; its copy is the one that counts.
   */
  keptQueryParameters?: readonly string[]
  /**
   * The application's route patterns (`/contests/:slug`). A failed request
   * that matches one is filed by it, so a route over many slugs is one fault.
   * Digits and ids are folded on the server without one.
   */
  routes?: readonly string[]
  /**
   * Declares that the page runs script from files alone: the content security
   * policy has no `'unsafe-inline'`, nonce, or hash in `script-src`, as the
   * framework's own policy does when its server serves the page. A frame at
   * the page's own path is then script something else injected. Leave it off
   * behind a server that runs inline script, such as Vite's development
   * server, or real faults are lost.
   */
  inlineScriptForbidden?: boolean
  /** Most reports one page load sends. */
  maxPerPageLoad?: number
  /**
   * Reports the application never wants filed, on top of the noise the
   * reporter already leaves out.
   */
  ignore?: (report: BrowserErrorReport) => boolean
}

/**
 * Most reports one page load sends, unless the application says otherwise.
 *
 * Matches the server's budget of thirty an hour per client: ten from a page
 * that is falling apart, and the rest of the hour for the next two loads. A
 * page past it is broken in a way the first ten already said.
 */
export const MAX_REPORTS_PER_PAGE_LOAD = 10

/**
 * Longest message sent, in characters.
 *
 * The server keeps 500 of it as the summary and 2,000 in the signature, so
 * anything longer only risks the report outgrowing a `keepalive` request (a
 * rejected object serialized whole can be any size).
 */
const MESSAGE_LIMIT = 2_000

/**
 * Longest stack sent, in characters.
 *
 * The server reads no more than this, and a `keepalive` request carries at
 * most 64 KB, so the rest would only risk the report not leaving at all.
 */
const STACK_LIMIT = 16_000

/** Where the framework mounts the reporting routes, under the prefix. */
const REPORTING_PREFIX = 'reporting/'

/** Where a request's send time rides in ky's context, from `init` to `beforeError`. */
const SENT_AT = 'anubisReporterSentAt'

/**
 * A URL's query or fragment, up to a stack frame's `:line:column` or the URL's
 * end: an absolute URL's, or a path's (`/api/invitations?claim=..`). ky names
 * a request's whole URL in its errors, query included, an application's own
 * message can name a path with its query as easily, and a query can carry
 * anything a page put in it. The server drops the same.
 */
const URL_QUERY = /((?:https?:\/\/[^\s?#'"()/]+)?\/[^\s?#'"()]*)[?#][^\s'"()]*?((?::[0-9]+:[0-9]+)?(?:[\s'"()]|$))/g

/** A UTF-16 surrogate without its other half, which no JSON parser takes back. */
const LONE_SURROGATE = /[\uD800-\uDBFF](?![\uDC00-\uDFFF])|(?<![\uD800-\uDBFF])[\uDC00-\uDFFF]/g

/**
 * Builds the reporter that sends the browser's faults to the server.
 *
 * Five kinds are captured: an error nothing caught, a rejected promise nothing
 * handled (both once `install` is called), a render an
 * `ErrorReportingBoundary` caught, a `5xx` no application answered, and
 * requests that never got an answer (the last two by adding `hooks` to every
 * ky client). Each is sent once per page load (repeats are dropped), at most
 * `maxPerPageLoad` in all, with `fetch`'s `keepalive` so a report outlives the
 * page that is closing. Sending never throws and never retries: a report is
 * worth less than the page it is about.
 *
 * Left out on purpose:
 * - Whatever `isApplicationFault` says is the browser, an extension, injected
 *   script, an embedded browser, or a refusal the page forgot to catch.
 * - A `5xx` that carries `x-request-id`: the application answered it, so its
 *   server either reported the cause itself or answered on purpose (billing
 *   switched off, load shed). A `5xx` without one (a proxy's `502`, a
 *   gateway's `504`) is something only the browser saw.
 * - A request with no answer that the page's own life explains; see
 *   `createConnectionWatch`.
 * - A chunk that failed to load where `lazyWithReload` reloads the page, or
 *   could not.
 * - Anything to the reporting routes themselves.
 *
 * Every URL's query and fragment is dropped from the message and the stack
 * before a report leaves, and the page's and a request's query values are
 * masked but for `keptQueryParameters`.
 */
export function createErrorReporter(options: ErrorReporterOptions) {
  const prefix = (options.prefix ?? '/').replace(/\/?$/, '/')
  const endpoint = `${prefix}${REPORTING_PREFIX}errors`
  const maxPerPageLoad = options.maxPerPageLoad ?? MAX_REPORTS_PER_PAGE_LOAD
  const kept = options.keptQueryParameters ?? []
  const routes = options.routes ?? []
  const verdictOptions = { inlineScriptForbidden: options.inlineScriptForbidden ?? false }

  const sent = new Set<string>()
  const unreportable = new WeakSet<object>()

  function currentPage() {
    const page = options.page?.() ?? `${window.location.pathname}${window.location.search}`
    return maskQuery(page, kept)
  }

  function send(report: BrowserErrorReport) {
    if (!isApplicationFault(report, verdictOptions) || options.ignore?.(report)) {
      console.debug('Anubis error reporter left out a report as no fault of the application\'s', report.message)
      return
    }

    const key = dedupeKey(report)
    if (sent.has(key)) {
      return
    }
    if (sent.size >= maxPerPageLoad) {
      console.debug('Anubis error reporter reached its limit for this page load', report.message)
      return
    }
    sent.add(key)

    const body = {
      kind: report.kind,
      message: clipped(withoutQueries(report.message), MESSAGE_LIMIT),
      stack: report.stack && clipped(withoutQueries(report.stack), STACK_LIMIT),
      component_stack: report.componentStack && clipped(withoutQueries(report.componentStack), STACK_LIMIT),
      page: report.page,
      build: report.build,
      request: report.request,
      unanswered: report.unanswered,
    }

    try {
      fetch(endpoint, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(body),
        credentials: 'same-origin',
        keepalive: true,
      }).catch((error: unknown) => {
        console.debug('Anubis error reporter could not send a report', error)
      })
    }
    catch (error) {
      console.debug('Anubis error reporter could not send a report', error)
    }
  }

  /** Whether `url` is one of the reporting routes, which are never reported on. */
  function isReportingRoute(url: URL) {
    return url.pathname.startsWith(`${new URL(prefix, window.location.href).pathname}${REPORTING_PREFIX}`)
  }

  /**
   * Runs `reporting`, and never lets it throw: the reporter runs inside the
   * application's own requests, events, and timers, and a throw there (from
   * the application's `page` or `ignore`, say) would fail what it was
   * watching.
   */
  function guarded(reporting: () => void) {
    try {
      reporting()
    }
    catch (error) {
      console.debug('Anubis error reporter failed while reporting', error)
    }
  }

  const watch = createConnectionWatch({
    send(unanswered) {
      guarded(() => {
        const [ first ] = unanswered
        const message = unanswered.length === 1
          ? `${first.method} ${first.path} got no answer`
          : `${unanswered.length} requests got no answer together`
        send({
          kind: 'connection',
          message,
          page: currentPage(),
          build: options.build,
          unanswered,
        })
      })
    },
  })

  /** Reports `error`, thrown or rejected somewhere the application did not catch. */
  function reportError(error: unknown, kind: 'error' | 'rejection' | 'render', componentStack?: string) {
    if (typeof error === 'object' && error !== null && unreportable.has(error)) {
      console.debug('Anubis error reporter left out a failure it was told is no fault', error)
      return
    }

    guarded(() => {
      const { message, stack } = describeThrown(error)
      send({
        kind,
        message,
        stack,
        componentStack,
        page: currentPage(),
        build: options.build,
      })
    })
  }

  /** Reports `response` to `request`, when it is a `5xx` only the browser saw. */
  function reportResponse(request: Request, response: Response) {
    guarded(() => {
      if (response.status < 500) {
        return
      }
      if (response.headers.has('x-request-id')) {
        // The application answered it; its server is the one to say why.
        return
      }

      const url = new URL(request.url, window.location.href)
      if (isReportingRoute(url)) {
        return
      }

      send({
        kind: 'request',
        message: `${request.method} ${url.pathname} answered ${response.status}`,
        page: currentPage(),
        build: options.build,
        request: {
          method: request.method,
          path: maskQuery(`${url.pathname}${url.search}`, kept),
          route: routeOf(url.pathname, routes),
          status: response.status,
        },
      })
    })
  }

  /** Holds a request that got no answer, for the connection watch to decide on. */
  function noteUnanswered(state: BeforeErrorState) {
    const { error, request } = state
    let why: UnansweredRequest['why']
    if (isTimeoutError(error)) {
      why = 'timeout'
    }
    else if (isNetworkError(error)) {
      why = 'network'
    }
    else {
      return
    }

    const url = new URL(request.url, window.location.href)
    if (isReportingRoute(url)) {
      return
    }
    watch.record(
      {
        method: request.method,
        path: maskQuery(`${url.pathname}${url.search}`, kept),
        route: routeOf(url.pathname, routes),
        why,
      },
      state.options.context[SENT_AT] as SentAt | undefined,
    )
  }

  /**
   * Listens for errors and rejections nothing else handled, and to the page's
   * lifecycle, until the returned function is called.
   */
  function install(target: Window = window) {
    function onError(event: ErrorEvent) {
      reportError(event.error ?? event.message, 'error')
    }
    function onRejection(event: PromiseRejectionEvent) {
      reportError(event.reason, 'rejection')
    }

    target.addEventListener('error', onError)
    target.addEventListener('unhandledrejection', onRejection)
    const stopWatching = watch.install(target)
    return () => {
      target.removeEventListener('error', onError)
      target.removeEventListener('unhandledrejection', onRejection)
      stopWatching()
    }
  }

  /**
   * ky hooks that report every `5xx` a client meets and every request that
   * never got an answer; add them to every client. Every one is there, so an
   * application merging hooks of its own can spread each list.
   */
  const hooks = {
    init: [
      (kyOptions: Options) => {
        // When it was sent, on both clocks, for the watch to judge it by.
        kyOptions.context = { ...kyOptions.context, [SENT_AT]: watch.sentNow() }
      },
    ],
    afterResponse: [
      (state: AfterResponseState) => {
        reportResponse(state.request, state.response)
      },
    ],
    beforeError: [
      (state: BeforeErrorState) => {
        guarded(() => noteUnanswered(state))
        return state.error
      },
    ],
  } satisfies Hooks

  return {
    install,
    reportError,
    reportResponse,
    hooks,
    lazyWithReload: createLazyWithReload(options.build, unreportable),
  } as const
}

export type ErrorReporter = ReturnType<typeof createErrorReporter>

/** A thrown value's message and stack, whatever was thrown. */
export function describeThrown(value: unknown): { message: string, stack?: string } {
  if (value instanceof Error) {
    return {
      message: String(value),
      stack: value.stack,
    }
  }
  if (typeof value === 'string') {
    return { message: value }
  }

  try {
    return { message: `A non-error was thrown: ${JSON.stringify(value)}` }
  }
  catch {
    return { message: `A non-error was thrown: ${String(value)}` }
  }
}

/** `text` with every URL's query and fragment dropped. */
function withoutQueries(text: string) {
  return text.replace(URL_QUERY, '$1$2')
}

/**
 * `text` cut to `limit` UTF-16 units, with no surrogate left without its other
 * half: a cut through an emoji, or one the page itself held, would make the
 * whole report a body the server cannot parse.
 */
function clipped(text: string, limit: number) {
  return text
    .slice(0, limit)
    .replace(LONE_SURROGATE, '\uFFFD')
}

/**
 * What makes two reports the same, for one page load.
 *
 * A render error is also thrown to `window` in development, so the kind is
 * left out for thrown faults: one fault is one report however it surfaced.
 */
function dedupeKey(report: BrowserErrorReport) {
  if (report.request) {
    const { method, route, path, status } = report.request
    return `request ${method} ${route ?? path} ${status}`
  }
  if (report.unanswered) {
    const requests = report.unanswered.map(
      (request) => `${request.method} ${request.route ?? request.path} ${request.why}`,
    )
    return `connection ${requests.join(', ')}`
  }
  const firstFrame = report.stack
    ?.split('\n')
    .find((line) => /:\d+:\d+/.test(line))
    ?.trim()
  return `thrown ${report.message}\n${firstFrame ?? ''}`
}
