// Copyright © 2026 Jalapeno Labs

// Core
import { describe, expect, it } from 'vitest'

// Utility
import ky from 'ky'

// Misc
import { createPlatformCredentialRoutes } from './platformCredentialRoutes'

const WIRE_CREDENTIAL = {
  name: 'STRIPE_SECRET_KEY',
  group: 'Stripe',
  label: 'Secret key',
  kind: 'secret',
  checkable: true,
  status: 'working',
  value: null,
  expires_at: '2027-03-01T12:00:00Z',
  expiry_source: 'provider',
  checked_at: '2026-12-06T10:00:00Z',
  verified_at: '2026-12-06T10:00:00Z',
  refused_at: null,
  refusal: null,
  value_set_at: '2026-12-06T09:59:00Z',
  value_set_by: 'Ada Lovelace',
}

type Sent = {
  method: string
  path: string
  body: unknown
}

/** The routes over a fetch that records each request and answers `answer`. */
function recordingRoutes(answer: unknown) {
  const sent: Sent[] = []
  const client = ky.create({
    prefix: 'http://localhost/',
    retry: 0,
    fetch: async (input) => {
      const request = input instanceof Request
        ? input
        : new Request(input)
      const text = await request.text()
      sent.push({
        method: request.method,
        path: new URL(request.url).pathname,
        body: text
          ? JSON.parse(text)
          : null,
      })
      return new Response(JSON.stringify(answer), {
        status: 200,
        headers: { 'content-type': 'application/json' },
      })
    },
  })

  return { routes: createPlatformCredentialRoutes(client), sent }
}

describe('listPlatformCredentials', () => {
  it('should read every credential in the screen\'s own shape', async () => {
    const { routes } = recordingRoutes({
      credentials: [ WIRE_CREDENTIAL ],
      problems: [ 'MAIL_FROM is required.' ],
    })

    const overview = await routes.listPlatformCredentials()

    expect(overview.problems).toEqual([ 'MAIL_FROM is required.' ])
    expect(overview.credentials[0]).toEqual({
      name: 'STRIPE_SECRET_KEY',
      group: 'Stripe',
      label: 'Secret key',
      kind: 'secret',
      checkable: true,
      status: 'working',
      value: null,
      expiresAt: '2027-03-01T12:00:00Z',
      expirySource: 'provider',
      checkedAt: '2026-12-06T10:00:00Z',
      verifiedAt: '2026-12-06T10:00:00Z',
      refusedAt: null,
      refusal: null,
      valueSetAt: '2026-12-06T09:59:00Z',
      valueSetBy: 'Ada Lovelace',
    })
  })
})

describe('setPlatformCredential', () => {
  it('should send the value and an absent expiry as null', async () => {
    const { routes, sent } = recordingRoutes({
      credential: WIRE_CREDENTIAL,
      check: { outcome: 'working', message: null },
    })

    const change = await routes.setPlatformCredential('STRIPE_SECRET_KEY', {
      value: 'sk_test_generated',
    })

    expect(sent).toEqual([{
      method: 'PUT',
      path: '/platform/credentials/STRIPE_SECRET_KEY',
      body: { value: 'sk_test_generated', expires_at: null },
    }])
    expect(change.check).toEqual({ outcome: 'working', message: null })
    expect(change.credential.expirySource).toBe('provider')
  })
})

describe('setPlatformCredentialExpiry', () => {
  it('should send a null expiry to clear it', async () => {
    const { routes, sent } = recordingRoutes({ credential: WIRE_CREDENTIAL, check: null })

    await routes.setPlatformCredentialExpiry('STRIPE_SECRET_KEY', null)

    expect(sent[0]).toEqual({
      method: 'PUT',
      path: '/platform/credentials/STRIPE_SECRET_KEY/expiry',
      body: { expires_at: null },
    })
  })
})

describe('clearPlatformCredential', () => {
  it('should delete the named credential', async () => {
    const { routes, sent } = recordingRoutes({ credential: WIRE_CREDENTIAL, check: null })

    await routes.clearPlatformCredential('STRIPE_SECRET_KEY')

    expect(sent[0]).toMatchObject({
      method: 'DELETE',
      path: '/platform/credentials/STRIPE_SECRET_KEY',
    })
  })
})
