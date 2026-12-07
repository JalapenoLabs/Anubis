// Copyright © 2026 Jalapeno Labs

import type { AfterResponseState, Hooks } from 'ky'

// Utility
import { isHTTPError } from 'ky'

/** What failed in the browser, which the server turns into a report's kind. */
export type BrowserErrorKind = 'error' | 'rejection' | 'render' | 'request'

/** The request a `request` report is about. */
export type FailedRequest = {
  method: string
  /** Its path, never its query. */
  path: string
  status: number
}

/** One fault, as the reporter sends it to `POST /reporting/errors`. */
export type BrowserErrorReport = {
  kind: BrowserErrorKind
  message: string
  stack?: string
  /** For a render, React's component stack. */
  componentStack?: string
  /** The page's path, never its query or fragment, which can carry tokens. */
  page: string
  version: string
  request?: FailedRequest
}

export type ErrorReporterOptions = {
  /** The application's version, as the build stamped it. */
  version: string
  /** Path or URL the framework routes are mounted under. Defaults to same-origin. */
  prefix?: string
  /**
   * The page a report is about. Defaults to `location.pathname`, which is
   * right unless a path segment can carry a secret; never return the query or
   * the fragment.
   */
  page?: () => string
  /** Most reports one page load sends. */
  maxPerPageLoad?: number
  /**
   * Reports the application never wants filed, on top of the browser noise
   * the reporter already leaves out.
   */
  ignore?: (report: BrowserErrorReport) => boolean
}

/**
 * Most reports one page load sends.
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

/**
 * Frames that belong to the browser's own extensions rather than the page.
 *
 * An extension's script runs in the page and throws there, and nothing about
 * it is the application's to fix.
 */
const EXTENSION_SCHEMES = /^\s*(?:at\s+(?:.*?\()?|[^@\s]*@)?(?:chrome|moz|safari|safari-web)-extension:\/\//

/**
 * A URL's query or fragment, up to a stack frame's `:line:column` or the URL's
 * end. ky names a request's whole URL in its errors, query included, and a
 * query can carry anything a page put in it.
 */
const URL_QUERY = /(https?:\/\/[^\s?#'"()]+)[?#][^\s'"()]*?((?::\d+:\d+)?(?:[\s'"()]|$))/g

/**
 * Builds the reporter that sends the browser's faults to the server.
 *
 * Four kinds are captured: an error nothing caught, a rejected promise nothing
 * handled (both once `install` is called), a render an
 * `ErrorReportingBoundary` caught, and an API call answered with a `5xx` (by
 * adding `hooks` to every ky client). Each is sent once per page load
 * (repeats are dropped), at most `maxPerPageLoad` in all, with `fetch`'s
 * `keepalive` so a report outlives the page that is closing. Sending never
 * throws and never retries: a report is worth less than the page it is about.
 *
 * Left out on purpose:
 * - A cross-origin `Script error.`, which the browser strips of everything.
 * - `ResizeObserver loop` notices, which are the browser's, not faults.
 * - An error whose first frame is a browser extension's.
 * - A `5xx` that carries `x-request-id`: the application answered it, so its
 *   server either reported the cause itself or answered on purpose (billing
 *   switched off, load shed). A `5xx` without one (a proxy's `502`, a
 *   gateway's `504`) is something only the browser saw.
 * - A rejected `HTTPError` for a `5xx`, which the request hook decided on.
 * - Anything to the reporting routes themselves.
 *
 * Every URL's query and fragment is dropped from the message and the stack
 * before a report leaves, as the page is sent as its path alone.
 */
export function createErrorReporter(options: ErrorReporterOptions) {
  const prefix = (options.prefix ?? '/').replace(/\/?$/, '/')
  const endpoint = `${prefix}${REPORTING_PREFIX}errors`
  const maxPerPageLoad = options.maxPerPageLoad ?? MAX_REPORTS_PER_PAGE_LOAD

  const sent = new Set<string>()

  function currentPage() {
    if (options.page) {
      return options.page()
    }
    return window.location.pathname
  }

  function send(report: BrowserErrorReport) {
    if (isNoise(report) || options.ignore?.(report)) {
      console.debug('Anubis error reporter left out a report as noise', report.message)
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
      message: withoutQueries(report.message).slice(0, MESSAGE_LIMIT),
      stack: report.stack && withoutQueries(report.stack).slice(0, STACK_LIMIT),
      component_stack: report.componentStack && withoutQueries(report.componentStack).slice(0, STACK_LIMIT),
      page: report.page,
      version: report.version,
      request: report.request && {
        method: report.request.method,
        path: report.request.path,
        status: report.request.status,
      },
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

  /** Reports `error`, thrown or rejected somewhere the application did not catch. */
  function reportError(error: unknown, kind: 'error' | 'rejection' | 'render', componentStack?: string) {
    if (kind === 'rejection' && isHTTPError(error) && error.response.status >= 500) {
      // The request hook decided on this one, by its route.
      return
    }

    const { message, stack } = describeThrown(error)
    send({
      kind,
      message,
      stack,
      componentStack,
      page: currentPage(),
      version: options.version,
    })
  }

  /** Reports `response` to `request`, when it is a `5xx` only the browser saw. */
  function reportResponse(request: Request, response: Response) {
    if (response.status < 500) {
      return
    }
    if (response.headers.has('x-request-id')) {
      // The application answered it; its server is the one to say why.
      return
    }

    const url = new URL(request.url, window.location.href)
    if (url.pathname.startsWith(`${new URL(prefix, window.location.href).pathname}${REPORTING_PREFIX}`)) {
      return
    }

    send({
      kind: 'request',
      message: `${request.method} ${url.pathname} answered ${response.status}`,
      page: currentPage(),
      version: options.version,
      request: {
        method: request.method,
        path: url.pathname,
        status: response.status,
      },
    })
  }

  /**
   * Listens for errors and rejections nothing else handled, until the
   * returned function is called.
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
    return () => {
      target.removeEventListener('error', onError)
      target.removeEventListener('unhandledrejection', onRejection)
    }
  }

  /** ky hooks that report every `5xx` a client meets; add them to every client. */
  const hooks: Hooks = {
    afterResponse: [
      (state: AfterResponseState) => {
        reportResponse(state.request, state.response)
      },
    ],
  }

  return {
    install,
    reportError,
    reportResponse,
    hooks,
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

/** Whether `report` is the browser talking, rather than the application failing. */
function isNoise(report: BrowserErrorReport) {
  if (report.message === 'Script error.' && !report.stack) {
    return true
  }
  if (report.message.includes('ResizeObserver loop')) {
    return true
  }
  const firstFrame = report.stack
    ?.split('\n')
    .find((line) => /:\d+:\d+/.test(line))
  return Boolean(firstFrame && EXTENSION_SCHEMES.test(firstFrame))
}

/**
 * What makes two reports the same, for one page load.
 *
 * A render error is also thrown to `window` in development, so the kind is
 * left out for thrown faults: one fault is one report however it surfaced.
 */
function dedupeKey(report: BrowserErrorReport) {
  if (report.request) {
    return `request ${report.request.method} ${report.request.path} ${report.request.status}`
  }
  const firstFrame = report.stack
    ?.split('\n')
    .find((line) => /:\d+:\d+/.test(line))
    ?.trim()
  return `thrown ${report.message}\n${firstFrame ?? ''}`
}
