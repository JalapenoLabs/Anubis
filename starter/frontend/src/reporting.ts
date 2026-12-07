// Copyright © 2026 Jalapeno Labs

// Misc
import { createErrorReporter } from '@jalapenolabs/anubis'

/**
 * The version this build of the frontend is, as `vite.config.ts` stamped it
 * from `package.json`. Unstamped (a test run) it reads as development.
 */
export const APP_VERSION = import.meta.env.VITE_APP_VERSION ?? 'development'

/**
 * Where every fault in the browser goes: an error nothing caught, a rejection
 * nothing handled, a render the boundary in `main.tsx` caught, and a `5xx`
 * only the browser saw. The server files each as one GitHub issue however
 * often it happens. See docs/reporting.md.
 */
export const errorReporter = createErrorReporter({ version: APP_VERSION })
