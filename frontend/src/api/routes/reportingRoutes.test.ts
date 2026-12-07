// Copyright © 2026 Jalapeno Labs

// Core
import { describe, expect, it } from 'vitest'

// Utility
import ky from 'ky'

// Misc
import { createReportingRoutes } from './reportingRoutes'

describe('sendUserReport', () => {
  it('should send the report in the wire shape and answer its id', async () => {
    const sent: { url: string, body: unknown }[] = []
    const client = ky.create({
      prefix: 'http://localhost/',
      retry: 0,
      fetch: async (input) => {
        const request = input instanceof Request
          ? input
          : new Request(input)
        sent.push({ url: request.url, body: JSON.parse(await request.text()) })
        return new Response(JSON.stringify({ id: 'report-1' }), {
          status: 202,
          headers: { 'content-type': 'application/json' },
        })
      },
    })

    const answer = await createReportingRoutes(client).sendUserReport({
      kind: 'bug',
      message: 'Saving does nothing.',
      page: '/settings',
      version: '1.4.0',
      email: 'ada@example.com',
      turnstileToken: 'token-from-the-widget',
    })

    expect(answer).toEqual({ id: 'report-1' })
    expect(sent).toEqual([{
      url: 'http://localhost/reporting/user-reports',
      body: {
        kind: 'bug',
        message: 'Saving does nothing.',
        page: '/settings',
        version: '1.4.0',
        email: 'ada@example.com',
        turnstile_token: 'token-from-the-widget',
      },
    }])
  })
})
