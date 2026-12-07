// Copyright © 2026 Jalapeno Labs

import type { WebhookEndpoint } from '../../api/routes/webhookRoutes'

// UI
import { WebhookEndpointsCard } from './WebhookEndpointsCard'

// Utility
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { fireEvent, screen, waitFor } from '@testing-library/react'

// Misc
import { renderWithProviders } from '../../testing/harness'

const TEAM_ID = '5c1a2b3c-0000-4000-8000-0000000000aa'
const ENDPOINT_ID = '5c1a2b3c-0000-4000-8000-0000000000bb'
const DEVELOPERS = `/developers/teams/${TEAM_ID}`

const DISCORD_ENDPOINT: WebhookEndpoint = {
  id: ENDPOINT_ID,
  team_id: TEAM_ID,
  url: 'https://discord.com/api/webhooks/42/…',
  description: null,
  event_types: [ 'server.started' ],
  active: true,
  format: 'discord',
  resource_kind: null,
  resource_id: null,
  created_at: '2026-01-01T00:00:00Z',
  updated_at: '2026-01-01T00:00:00Z',
}

/** The events the application declares, as the catalog route answers. */
const CATALOG = {
  webhook_events: [{
    event_type: 'server.started',
    label: 'Server started',
    description: 'A server finished starting.',
  }],
  lifecycle_actions: [ 'created', 'updated', 'destroyed' ],
  formats: [ 'json', 'discord', 'slack' ],
}

type Sent = {
  method: string
  pathname: string
  body: unknown
}

type Context = {
  sent: Sent[]
  endpoints: WebhookEndpoint[]
}

function jsonResponse(status: number, body: unknown) {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'content-type': 'application/json' },
  })
}

/**
 * A Developers backend that records every request and keeps its endpoints in
 * `context.endpoints`, so a write is visible to the list read that follows.
 */
function stubDevelopers(context: Context) {
  vi.stubGlobal('fetch', async (input: Request | string | URL, init?: RequestInit) => {
    const request = input instanceof Request
      ? input
      : new Request(new URL(String(input), 'http://localhost'), init)
    const { pathname } = new URL(request.url, 'http://localhost')
    const text = await request.text()
    context.sent.push({
      method: request.method,
      pathname,
      body: text
        ? JSON.parse(text)
        : null,
    })

    if (pathname === `${DEVELOPERS}/webhook-events`) {
      return jsonResponse(200, CATALOG)
    }
    if (pathname === `${DEVELOPERS}/webhook-endpoints` && request.method === 'POST') {
      context.endpoints = [ DISCORD_ENDPOINT ]
      return jsonResponse(201, { webhook_endpoint: DISCORD_ENDPOINT, secret: null })
    }
    if (pathname === `${DEVELOPERS}/webhook-endpoints`) {
      return jsonResponse(200, { webhook_endpoints: context.endpoints })
    }
    if (pathname === `${DEVELOPERS}/webhook-endpoints/${ENDPOINT_ID}/test`) {
      return jsonResponse(201, {
        webhook_delivery: {
          id: 'delivery-test',
          webhook_endpoint_id: ENDPOINT_ID,
          event_type: 'webhook.test',
          payload: { test: true },
          status: 'pending',
          attempts: 0,
          response_status: null,
          last_error: null,
          delivered_at: null,
          created_at: '2026-01-02T00:00:00Z',
          updated_at: '2026-01-02T00:00:00Z',
        },
      })
    }
    if (pathname === `${DEVELOPERS}/webhook-endpoints/${ENDPOINT_ID}/deliveries`) {
      return jsonResponse(200, {
        webhook_deliveries: [{
          id: 'delivery-test',
          webhook_endpoint_id: ENDPOINT_ID,
          event_type: 'webhook.test',
          payload: { test: true },
          status: 'delivered',
          attempts: 1,
          response_status: 204,
          last_error: null,
          delivered_at: '2026-01-02T00:00:01Z',
          created_at: '2026-01-02T00:00:00Z',
          updated_at: '2026-01-02T00:00:01Z',
        }],
        pagination: { page: 1, limit: 25, total_items: 1, total_pages: 1 },
      })
    }

    console.debug('the webhook card asked for an unstubbed path', pathname)
    return jsonResponse(404, {})
  })
}

function sentTo(context: Context, method: string, pathname: string) {
  return context.sent.filter((sent) => sent.method === method && sent.pathname === pathname)
}

describe('WebhookEndpointsCard', () => {
  beforeEach<Context>((context) => {
    context.sent = []
    context.endpoints = []
    stubDevelopers(context)
  })

  it<Context>('should subscribe a Discord endpoint to a declared event, with no secret to show', async (context) => {
    renderWithProviders(<WebhookEndpointsCard teamId={TEAM_ID} canManage />)

    // The declared event is offered once the catalog has loaded.
    expect(await screen.findByText(/one of server\.started/)).toBeTruthy()

    fireEvent.click(screen.getByRole('radio', { name: 'Discord' }))
    fireEvent.change(screen.getByLabelText(/Endpoint URL/), {
      target: { value: 'https://discord.com/api/webhooks/42/token' },
    })
    fireEvent.change(screen.getByLabelText(/Event types/), {
      target: { value: 'server.started' },
    })

    const subscribe = screen.getByRole('button', { name: 'Subscribe endpoint' })
    await waitFor(() => expect(subscribe.hasAttribute('disabled')).toBe(false))
    fireEvent.click(subscribe)

    await waitFor(() => {
      expect(sentTo(context, 'POST', `${DEVELOPERS}/webhook-endpoints`)).toHaveLength(1)
    })
    expect(sentTo(context, 'POST', `${DEVELOPERS}/webhook-endpoints`)[0].body).toEqual({
      url: 'https://discord.com/api/webhooks/42/token',
      event_types: [ 'server.started' ],
      format: 'discord',
    })

    // A chat endpoint is posted unsigned, so there is no secret to hand over.
    expect(await screen.findByText(DISCORD_ENDPOINT.url)).toBeTruthy()
    expect(screen.queryByText('Your signing secret')).toBeNull()
  })

  it<Context>('should name an event nobody declared and refuse to subscribe it', async () => {
    renderWithProviders(<WebhookEndpointsCard teamId={TEAM_ID} canManage />)
    await screen.findByText(/one of server\.started/)

    fireEvent.change(screen.getByLabelText(/Endpoint URL/), {
      target: { value: 'https://example.com/hooks' },
    })
    fireEvent.change(screen.getByLabelText(/Event types/), {
      target: { value: 'server.started, server.exploded' },
    })

    expect(await screen.findByText('Not an event: server.exploded')).toBeTruthy()
    expect(
      screen.getByRole('button', { name: 'Subscribe endpoint' }).hasAttribute('disabled'),
    ).toBe(true)
  })

  it<Context>('should not refuse a declared event while the list is missing, and offer a retry', async (context) => {
    let catalogReads = 0
    const answer = globalThis.fetch
    vi.stubGlobal('fetch', async (input: Request | string | URL, init?: RequestInit) => {
      const request = input instanceof Request
        ? input
        : new Request(new URL(String(input), 'http://localhost'), init)
      if (new URL(request.url).pathname === `${DEVELOPERS}/webhook-events`) {
        catalogReads += 1
        if (catalogReads === 1) {
          return jsonResponse(500, { message: 'Something went wrong.' })
        }
      }
      return answer(input, init)
    })

    renderWithProviders(<WebhookEndpointsCard teamId={TEAM_ID} canManage />)
    fireEvent.change(await screen.findByLabelText(/Event types/), {
      target: { value: 'server.started' },
    })

    // The failed read is said, not mistaken for "server.started is not an event".
    expect(await screen.findByText('This application’s own events didn’t load.')).toBeTruthy()
    expect(screen.queryByText(/Not an event/)).toBeNull()

    fireEvent.click(screen.getByRole('button', { name: 'Tap to reload' }))
    expect(await screen.findByText(/one of server\.started/)).toBeTruthy()
    expect(screen.queryByText('This application’s own events didn’t load.')).toBeNull()
    expect(context.sent.length).toBeGreaterThan(0)
  })

  it<Context>('should send a test and open the delivery log it reads in', async (context) => {
    context.endpoints = [ DISCORD_ENDPOINT ]
    renderWithProviders(<WebhookEndpointsCard teamId={TEAM_ID} canManage />)

    fireEvent.click(await screen.findByRole('button', { name: 'Send test' }))

    await waitFor(() => {
      expect(
        sentTo(context, 'POST', `${DEVELOPERS}/webhook-endpoints/${ENDPOINT_ID}/test`),
      ).toHaveLength(1)
    })
    expect(await screen.findByText('webhook.test')).toBeTruthy()
    expect(screen.getByText('Delivered')).toBeTruthy()
  })
})
