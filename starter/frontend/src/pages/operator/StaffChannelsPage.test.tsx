// Copyright © 2026 Jalapeno Labs

// UI
import { App } from '../../App'

// Utility
import { describe, expect, it, vi } from 'vitest'
import { fireEvent, screen, waitFor } from '@testing-library/react'

// Misc
import { renderWithProviders, stubFetch } from '../../testing/harness'
import { UrlTree } from '../../urls'

/** The signed-in account, an operator unless a case says otherwise. */
function user(platformRoles: string[]) {
  return {
    id: '3f1a2b3c-0000-4000-8000-0000000000ff',
    email: 'ops@example.com',
    email_verified: true,
    first_name: null,
    last_name: null,
    time_zone: 'UTC',
    locale: 'en-US',
    platform_roles: platformRoles,
    created_at: '2026-01-01T00:00:00Z',
  }
}

/** One channel as the server lists it, its address shown with the token hidden. */
function channel(overrides: Record<string, unknown>) {
  return {
    id: '7d0c1e2f-0000-4000-8000-000000000001',
    name: 'Critical',
    kind: 'slack',
    address: 'https://hooks.slack.com/services/T0/B0/…',
    event_types: [ 'error_report.filed' ],
    active: true,
    pause_reason: null,
    created_at: '2026-12-07T10:00:00Z',
    updated_at: '2026-12-07T10:00:00Z',
    ...overrides,
  }
}

const EVENTS = [
  {
    event_type: 'account.signed_up',
    label: 'Sign-up',
    description: 'Someone created an account.',
  },
  {
    event_type: 'error_report.filed',
    label: 'New error report',
    description: 'An internal error was filed as a new issue in the tracker.',
  },
]

function stubChannels(
  platformRoles: string[],
  channels: unknown[],
  more: Parameters<typeof stubFetch>[0] = {},
) {
  stubFetch({
    ...more,
    '/auth/me': {
      status: 200,
      body: { user: user(platformRoles) },
    },
    '/tenancy/memberships': {
      status: 200,
      body: { organizations: []},
    },
    '/platform/staff-channel-events': {
      status: 200,
      body: { events: EVENTS },
    },
    '/platform/staff-channels': {
      status: 200,
      body: { staff_channels: channels, staff_channel: channels[0] },
    },
  })
}

describe('StaffChannelsPage', () => {
  it('should list each channel with its events by label, and say why one was paused', async () => {
    stubChannels([ 'operator' ], [
      channel({}),
      channel({
        id: '7d0c1e2f-0000-4000-8000-000000000002',
        name: 'Growth',
        kind: 'discord',
        event_types: [ 'account.signed_up' ],
        active: false,
        pause_reason: 'Discord refused its address: Unknown Webhook',
      }),
    ])

    renderWithProviders(<App />, UrlTree.operatorStaffChannels)

    expect(await screen.findByRole('link', { name: 'Critical' })).toBeDefined()
    expect(screen.getByRole('link', { name: 'Growth' })).toBeDefined()
    expect(screen.getByText('New error report')).toBeDefined()
    expect(screen.getByText('Sign-up')).toBeDefined()
    expect(screen.getByText('Live')).toBeDefined()
    expect(screen.getByText('Paused')).toBeDefined()
    expect(screen.getByRole('button', { name: 'New channel' })).toBeDefined()
  })

  it('should offer the first channel when there is none', async () => {
    stubChannels([ 'operator' ], [])

    renderWithProviders(<App />, UrlTree.operatorStaffChannels)

    expect(await screen.findByText('No staff channels yet')).toBeDefined()
    expect(screen.getAllByRole('button', { name: 'New channel' })).toHaveLength(2)
  })

  it('should not draw the channels for an account without the grant', async () => {
    stubChannels([], [ channel({}) ])

    renderWithProviders(<App />, UrlTree.operatorStaffChannels)

    expect(
      await screen.findByText('You don\'t have access to the deployment\'s staff channels.'),
    ).toBeDefined()
    expect(screen.queryByText('Critical')).toBeNull()
  })
})

describe('NewStaffChannelPage', () => {
  it('should add a channel and open it, where its log is', async () => {
    const created = channel({ name: 'Errors', event_types: []})
    stubChannels([ 'operator' ], [ created ], {
      [`/platform/staff-channels/${created.id}/deliveries`]: {
        status: 200,
        body: {
          deliveries: [],
          pagination: { page: 1, limit: 25, total_items: 0, total_pages: 0 },
        },
      },
    })

    renderWithProviders(<App />, UrlTree.operatorStaffChannelNew)

    fireEvent.change(await screen.findByLabelText(/^Name/), {
      target: { value: 'Errors' },
    })
    fireEvent.change(screen.getByLabelText(/^Webhook address/), {
      target: { value: 'https://hooks.slack.com/services/T0/B0/generated' },
    })
    const add = screen.getByRole('button', { name: 'Add channel' })
    await waitFor(() => {
      expect(add.hasAttribute('disabled')).toBe(false)
    })
    fireEvent.click(add)

    expect(await screen.findByRole('heading', { name: /Errors/ })).toBeDefined()
    expect(await screen.findByText('Nothing has been sent yet.')).toBeDefined()
  })
})

describe('StaffChannelPage', () => {
  const live = channel({})
  const emptyLog = {
    status: 200,
    body: {
      deliveries: [],
      pagination: { page: 1, limit: 25, total_items: 0, total_pages: 0 },
    },
  }

  it('should keep an unsaved edit when the channel is paused (regression)', async () => {
    // The server's list follows the pause, as the real one does, so the page
    // receives a changed channel underneath the edit.
    let stored = live
    const respond = (body: unknown) => new Response(JSON.stringify(body), {
      status: 200,
      headers: { 'content-type': 'application/json' },
    })
    vi.stubGlobal('fetch', async (input: Request | string | URL) => {
      const request = input instanceof Request
        ? input
        : new Request(new URL(String(input), 'http://localhost'))
      const { pathname } = new URL(request.url, 'http://localhost')
      const answers: Record<string, () => unknown | Promise<unknown>> = {
        '/auth/me': () => ({ user: user([ 'operator' ]) }),
        '/tenancy/memberships': () => ({ organizations: []}),
        '/platform/staff-channel-events': () => ({ events: EVENTS }),
        '/platform/staff-channels': () => ({ staff_channels: [ stored ]}),
        [`/platform/staff-channels/${live.id}`]: async () => {
          const changes: { name?: string, active?: boolean } = await request.json()
          stored = {
            ...stored,
            ...changes.name === undefined ? {} : { name: changes.name },
            ...changes.active === undefined ? {} : { active: changes.active },
          }
          return { staff_channel: stored }
        },
        [`/platform/staff-channels/${live.id}/deliveries`]: () => emptyLog.body,
      }
      const answer = answers[pathname]
      if (!answer) {
        console.debug('the pause test has no response for', pathname)
        return new Response('{}', { status: 404 })
      }
      return respond(await answer())
    })

    renderWithProviders(<App />, `/operator/staff-channels/${live.id}`)

    const name = await screen.findByLabelText(/^Name/)
    fireEvent.change(name, { target: { value: 'Critical errors' }})
    fireEvent.click(screen.getByRole('button', { name: 'Actions' }))
    fireEvent.click(await screen.findByRole('menuitem', { name: 'Pause' }))

    expect(await screen.findByText('Channel paused.')).toBeDefined()
    await waitFor(() => {
      expect(screen.getAllByText('Paused').length).toBeGreaterThan(0)
    })
    expect(screen.getByLabelText(/^Name/)).toHaveProperty('value', 'Critical errors')
    const save = screen.getByRole('button', { name: 'Save' })
    expect(save.hasAttribute('disabled')).toBe(false)

    // Saving it leaves nothing more to save.
    fireEvent.click(save)
    expect(await screen.findByText('Channel saved.')).toBeDefined()
    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Save' }).hasAttribute('disabled')).toBe(true)
    })
  })

  it('should say the channels could not be loaded rather than leave the page (regression)', async () => {
    stubFetch({
      '/auth/me': {
        status: 200,
        body: { user: user([ 'operator' ]) },
      },
      '/tenancy/memberships': {
        status: 200,
        body: { organizations: []},
      },
      '/platform/staff-channel-events': {
        status: 200,
        body: { events: EVENTS },
      },
      '/platform/staff-channels': { status: 500 },
    })

    renderWithProviders(<App />, `/operator/staff-channels/${live.id}`)

    expect(await screen.findByText('The staff channels could not be loaded.')).toBeDefined()
    expect(screen.getByRole('button', { name: 'Try again' })).toBeDefined()
  })
})
