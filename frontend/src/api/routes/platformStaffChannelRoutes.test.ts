// Copyright © 2026 Jalapeno Labs

// Core
import { describe, expect, it } from 'vitest'

// Utility
import ky from 'ky'

// Misc
import { createPlatformStaffChannelRoutes } from './platformStaffChannelRoutes'

const WIRE_CHANNEL = {
  id: '0f6b0c1e-0000-4000-8000-000000000001',
  name: 'Critical',
  kind: 'slack',
  address: 'https://hooks.slack.com/services/T0/B0/…',
  event_types: [ 'error_report.filed', 'credential.failed' ],
  active: false,
  pause_reason: 'Slack refused its address: channel_is_archived',
  created_at: '2026-12-07T10:00:00Z',
  updated_at: '2026-12-07T11:00:00Z',
}

const WIRE_DELIVERY = {
  id: '0f6b0c1e-0000-4000-8000-000000000002',
  event_type: 'staff_channel.test',
  label: 'Test message',
  title: 'Staff channel test',
  status: 'sent',
  attempts: 1,
  response_status: 200,
  last_error: null,
  sent_at: '2026-12-07T11:00:01Z',
  created_at: '2026-12-07T11:00:00Z',
}

type Sent = {
  method: string
  path: string
  query: string
  body: unknown
}

/** The routes over a fetch that records each request and answers `answer`. */
function recordingRoutes(answer: unknown, status = 200) {
  const sent: Sent[] = []
  const client = ky.create({
    prefix: 'http://localhost/',
    retry: 0,
    fetch: async (input) => {
      const request = input instanceof Request
        ? input
        : new Request(input)
      const text = await request.text()
      const url = new URL(request.url)
      sent.push({
        method: request.method,
        path: url.pathname,
        query: url.search,
        body: text
          ? JSON.parse(text)
          : null,
      })
      if (status === 204) {
        return new Response(null, { status })
      }
      return new Response(JSON.stringify(answer), {
        status,
        headers: { 'content-type': 'application/json' },
      })
    },
  })
  return { routes: createPlatformStaffChannelRoutes(client), sent }
}

describe('listStaffChannels', () => {
  it('should read every channel in the screen\'s own shape', async () => {
    const { routes } = recordingRoutes({ staff_channels: [ WIRE_CHANNEL ]})

    const channels = await routes.listStaffChannels()

    expect(channels).toEqual([{
      id: WIRE_CHANNEL.id,
      name: 'Critical',
      kind: 'slack',
      address: 'https://hooks.slack.com/services/T0/B0/…',
      eventTypes: [ 'error_report.filed', 'credential.failed' ],
      active: false,
      pauseReason: 'Slack refused its address: channel_is_archived',
      createdAt: '2026-12-07T10:00:00Z',
      updatedAt: '2026-12-07T11:00:00Z',
    }])
  })
})

describe('listStaffChannelEvents', () => {
  it('should read each event\'s type, label, and description', async () => {
    const { routes } = recordingRoutes({
      events: [{
        event_type: 'account.signed_up',
        label: 'Sign-up',
        description: 'Someone created an account.',
      }],
    })

    const events = await routes.listStaffChannelEvents()

    expect(events).toEqual([{
      eventType: 'account.signed_up',
      label: 'Sign-up',
      description: 'Someone created an account.',
    }])
  })
})

describe('createStaffChannel', () => {
  it('should send the address once, with the events in the wire\'s spelling', async () => {
    const { routes, sent } = recordingRoutes({ staff_channel: WIRE_CHANNEL })

    await routes.createStaffChannel({
      name: 'Critical',
      kind: 'slack',
      address: 'https://hooks.slack.com/services/T0/B0/generated',
      eventTypes: [ 'error_report.filed' ],
    })

    expect(sent).toEqual([{
      method: 'POST',
      path: '/platform/staff-channels',
      query: '',
      body: {
        name: 'Critical',
        kind: 'slack',
        address: 'https://hooks.slack.com/services/T0/B0/generated',
        event_types: [ 'error_report.filed' ],
      },
    }])
  })
})

describe('updateStaffChannel', () => {
  it('should send only what changes, so the rest stays as it is', async () => {
    const { routes, sent } = recordingRoutes({ staff_channel: WIRE_CHANNEL })

    const updated = await routes.updateStaffChannel(WIRE_CHANNEL.id, { active: true })

    expect(sent[0]).toEqual({
      method: 'PATCH',
      path: `/platform/staff-channels/${WIRE_CHANNEL.id}`,
      query: '',
      body: { active: true },
    })
    expect(updated.pauseReason).toBe(WIRE_CHANNEL.pause_reason)
  })
})

describe('deleteStaffChannel', () => {
  it('should delete the named channel', async () => {
    const { routes, sent } = recordingRoutes(null, 204)

    await routes.deleteStaffChannel(WIRE_CHANNEL.id)

    expect(sent[0]).toMatchObject({
      method: 'DELETE',
      path: `/platform/staff-channels/${WIRE_CHANNEL.id}`,
    })
  })
})

describe('sendStaffChannelTest', () => {
  it('should answer the test\'s delivery as the log shows it', async () => {
    const { routes, sent } = recordingRoutes({ delivery: WIRE_DELIVERY }, 202)

    const delivery = await routes.sendStaffChannelTest(WIRE_CHANNEL.id)

    expect(sent[0]).toMatchObject({
      method: 'POST',
      path: `/platform/staff-channels/${WIRE_CHANNEL.id}/test`,
    })
    expect(delivery).toEqual({
      id: WIRE_DELIVERY.id,
      eventType: 'staff_channel.test',
      label: 'Test message',
      title: 'Staff channel test',
      status: 'sent',
      attempts: 1,
      responseStatus: 200,
      lastError: null,
      sentAt: '2026-12-07T11:00:01Z',
      createdAt: '2026-12-07T11:00:00Z',
    })
  })
})

describe('listStaffChannelDeliveries', () => {
  it('should ask for one page and read its place in the whole log', async () => {
    const { routes, sent } = recordingRoutes({
      deliveries: [ WIRE_DELIVERY ],
      pagination: { page: 2, limit: 10, total_items: 11, total_pages: 2 },
    })

    const page = await routes.listStaffChannelDeliveries(WIRE_CHANNEL.id, 2, 10)

    expect(sent[0]).toMatchObject({
      method: 'GET',
      path: `/platform/staff-channels/${WIRE_CHANNEL.id}/deliveries`,
      query: '?page=2&limit=10',
    })
    expect(page).toMatchObject({ page: 2, limit: 10, totalItems: 11, totalPages: 2 })
    expect(page.deliveries[0].title).toBe('Staff channel test')
  })
})
