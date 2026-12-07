// Copyright © 2026 Jalapeno Labs

// Misc
import { createErrorReporter } from '@jalapenolabs/anubis'
import { AUTH_ERROR_PARAM, DESTINATION_PARAM, DEVICE_RESULT_PARAM } from './urls'

/**
 * The build this frontend is, as `anubisBuild()` in `vite.config.ts` stamped
 * it. Unstamped (the development server, a test run) it reads as development.
 */
export const BUILD = import.meta.env.ANUBIS_BUILD ?? 'development'

/**
 * Where every fault in the browser goes: an error nothing caught, a rejection
 * nothing handled, a render the boundary in `main.tsx` caught, a `5xx` only
 * a gateway answered, and requests that never got an answer. The server files
 * each as one GitHub issue however often it happens. See docs/reporting.md.
 */
export const errorReporter = createErrorReporter({
  build: BUILD,
  // The parameters the app navigates with, whose values reproduce a fault;
  // every other value (a reset token, a device's code) is masked. The
  // backend keeps the same list, in `main.rs`.
  keptQueryParameters: [ DESTINATION_PARAM, AUTH_ERROR_PARAM, DEVICE_RESULT_PARAM ],
  // In production the backend serves the page under the framework's policy,
  // `script-src 'self'`, so no script of the page's own is inline. Vite's
  // development server runs inline script of its own.
  inlineScriptForbidden: import.meta.env.PROD,
})
