// Copyright © 2026 Jalapeno Labs

import type { BrowserErrorKind } from './createErrorReporter'

/**
 * Which reports are no fault of the application's, decided in the browser.
 *
 * The server decides the same again (`anubis::reporting::browser`), because
 * the endpoint is public and a tab running an older bundle sends whatever that
 * bundle says: this copy only saves the request.
 * `anubis/tests/fixtures/reporting/verdicts.json` holds the cases both copies
 * run, so the two cannot drift.
 */

/** What a verdict reads from a report. */
export type VerdictReport = {
  kind: BrowserErrorKind
  message: string
  stack?: string
  componentStack?: string
  /** The page's path, with or without its query. */
  page: string
}

export type VerdictOptions = {
  /**
   * Whether the content security policy lets the page run script from files
   * alone, which makes a frame at the page's own path code something else
   * injected. See `ErrorReporterOptions.inlineScriptForbidden`.
   */
  inlineScriptForbidden: boolean
}

/**
 * Where a frame ran: an optional scheme and host, a path, then `:line:column`,
 * in Chrome's `at fn (url:1:2)` and Firefox's `fn@url:1:2` alike. A script
 * injected inline is located at the page itself, `/` included.
 */
const FRAME_URL = /(?:([a-zA-Z][a-zA-Z0-9+.-]*):\/\/[^\s/()@]*)?(\/[^\s()@?#]*?)(?:[?#][^\s()@]*?)?:[0-9]+:[0-9]+/

/** A browser extension's scheme, in every browser, `ms-browser-extension` included. */
const EXTENSION_SCHEME = /^[a-z][a-z0-9+.-]*-extension$/i

/**
 * CefSharp's rejection when a page calls an object its host tore down: the
 * Chromium that .NET desktop applications embed, which email security
 * scanners open links in.
 */
const EMBEDDED_BRIDGE = new RegExp(
  '^(?:Error: )?Object Not Found Matching Id:[0-9]+, MethodName:[A-Za-z_$][A-Za-z0-9_$]*, ParamCount:[0-9]+$',
)

/**
 * How ky's errors begin, which is how a rejected one reads once described: an
 * `HTTPError` (a `4xx` is the caller's refusal surfacing where a page forgot
 * to catch it, and a `5xx` the request hook's to decide), and a `NetworkError`
 * or `TimeoutError` (the connection watch's). Matched by ky's own words, so a
 * `TimeoutError` a plain `fetch` met is still a fault.
 */
const KY_REJECTIONS = [
  'HTTPError: Request failed with ',
  'NetworkError: Request failed due to a network error: ',
  'TimeoutError: Request timed out: ',
]

/**
 * Whether `report` is the application's fault, and so worth sending.
 *
 * Left out:
 * - `Script error.` with no stack, and `ResizeObserver loop` notices: the
 *   browser talking.
 * - Frames of code injected into the page and none of the application's: an
 *   extension's (any `*-extension://` scheme), or, where inline script is
 *   forbidden, one at the page's own path. Injected code beside the
 *   application's is kept, because it can break the application's.
 * - A rejection that is exactly CefSharp's bridge refusal, with no stack.
 * - A rejection that is ky's `HTTPError`, `NetworkError`, or `TimeoutError`,
 *   by ky's own words: a `4xx` is the caller's refusal surfacing where a page
 *   forgot to catch it, and the rest are the request hooks' to decide.
 *
 * A report with no frames at all is kept: nothing places it outside the
 * application's code.
 */
export function isApplicationFault(report: VerdictReport, options: VerdictOptions): boolean {
  if (report.kind === 'request' || report.kind === 'connection') {
    return true
  }

  const message = report.message.trim()
  const stackless = !report.stack?.trim()
  if (stackless && message.replace(/\.+$/, '') === 'Script error') {
    return false
  }
  if (message.includes('ResizeObserver loop')) {
    return false
  }
  if (report.kind === 'rejection') {
    if (KY_REJECTIONS.some((rejection) => message.startsWith(rejection))) {
      return false
    }
    if (stackless && EMBEDDED_BRIDGE.test(message)) {
      return false
    }
  }

  return !ranOnlyInjectedCode(report, options)
}

/**
 * Whether at least one frame, in the stack or the component stack, is code
 * injected into the page and none is the application's.
 */
function ranOnlyInjectedCode(report: VerdictReport, options: VerdictOptions) {
  const page = report.page.split(/[?#]/)[0]

  let injected = 0
  let ours = 0
  for (const text of [ report.stack, report.componentStack ]) {
    for (const line of text?.split('\n') ?? []) {
      const frame = FRAME_URL.exec(line)
      if (!frame) {
        continue
      }

      const [ , scheme, path ] = frame
      const extension = Boolean(scheme && EXTENSION_SCHEME.test(scheme))
      const inline = options.inlineScriptForbidden && path === page
      if (extension || inline) {
        injected += 1
      }
      else {
        ours += 1
      }
    }
  }
  return injected > 0 && ours === 0
}
