// Copyright © 2026 Jalapeno Labs

import type { UserReportRequest } from '../types'
import type { KyInstance } from 'ky'

/**
 * The reporting route a person writes through, `POST /reporting/user-reports`.
 *
 * A browser's own faults go through the error reporter instead, which sends
 * with `fetch` so a report can outlive the page it is about.
 */
export function createReportingRoutes(client: KyInstance) {
  /**
   * Sends feedback or a bug report, answering its id.
   *
   * Signed in, the report is the account's. Signed out, it needs the
   * Turnstile widget's token; a refusal carries one of the `TURNSTILE_*`
   * codes, which `getApiErrorCode` reads.
   */
  async function sendUserReport(report: UserReportRequest): Promise<{ id: string }> {
    return client
      .post('reporting/user-reports', {
        json: {
          kind: report.kind,
          message: report.message,
          page: report.page,
          version: report.version,
          email: report.email,
          turnstile_token: report.turnstileToken,
        },
      })
      .json<{ id: string }>()
  }

  return { sendUserReport } as const
}
