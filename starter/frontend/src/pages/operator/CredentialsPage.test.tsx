// Copyright © 2026 Jalapeno Labs

// UI
import { App } from '../../App'

// Utility
import { describe, expect, it } from 'vitest'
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

/** One credential as the server lists it, never with a secret's value. */
function credential(overrides: Record<string, unknown>) {
  return {
    name: 'STRIPE_SECRET_KEY',
    group: 'Stripe',
    label: 'Secret key',
    kind: 'secret',
    checkable: true,
    status: 'unset',
    value: null,
    expires_at: null,
    expiry_source: null,
    checked_at: null,
    verified_at: null,
    refused_at: null,
    refusal: null,
    value_set_at: null,
    value_set_by: null,
    ...overrides,
  }
}

function stubCredentials(
  platformRoles: string[],
  credentials: unknown[],
  problems: string[] = [],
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
    '/platform/credentials': {
      status: 200,
      body: { credentials, problems },
    },
  })
}

describe('CredentialsPage', () => {
  it('should group credentials and say where each stands, never showing a secret', async () => {
    stubCredentials([ 'operator' ], [
      credential({
        status: 'refused',
        refusal: 'Stripe refused the key: Invalid API Key provided.',
        checked_at: new Date().toISOString(),
      }),
      credential({
        name: 'MAIL_FROM',
        group: 'Email',
        label: 'Sender',
        kind: 'setting',
        checkable: false,
        status: 'unverified',
        value: 'Acme <no-reply@acme.example>',
      }),
    ])

    renderWithProviders(<App />, UrlTree.operatorCredentials)

    expect(await screen.findByRole('heading', { name: 'Stripe' })).toBeDefined()
    expect(screen.getByRole('heading', { name: 'Email' })).toBeDefined()
    expect(screen.getByText('Refused')).toBeDefined()
    expect(screen.getByText('Stripe refused the key: Invalid API Key provided.')).toBeDefined()
    // A setting's value is shown; a secret's never arrives to be shown.
    expect(screen.getByText('Acme <no-reply@acme.example>')).toBeDefined()
    expect(screen.getAllByRole('button', { name: 'Replace' })).toHaveLength(2)
  })

  it('should head the page with what does not fit together', async () => {
    stubCredentials(
      [ 'operator' ],
      [ credential({}) ],
      [ 'STRIPE_SECRET_KEY is required: set alongside STRIPE_WEBHOOK_SECRET.' ],
    )

    renderWithProviders(<App />, UrlTree.operatorCredentials)

    expect(await screen.findByText('Needs attention')).toBeDefined()
    expect(
      screen.getByText('STRIPE_SECRET_KEY is required: set alongside STRIPE_WEBHOOK_SECRET.'),
    ).toBeDefined()
    expect(screen.getByRole('button', { name: 'Set' })).toBeDefined()
  })

  it('should forget a check of the value it replaced', async () => {
    const working = credential({ status: 'working' })
    stubCredentials([ 'operator' ], [ working ], [], {
      '/platform/credentials/STRIPE_SECRET_KEY/verify': {
        status: 200,
        body: {
          credential: working,
          check: { outcome: 'unavailable', message: 'Stripe could not be reached.' },
        },
      },
      '/platform/credentials/STRIPE_SECRET_KEY': {
        status: 200,
        body: {
          credential: working,
          check: { outcome: 'working', message: null },
        },
      },
    })

    renderWithProviders(<App />, UrlTree.operatorCredentials)

    fireEvent.click(await screen.findByRole('button', { name: 'Actions' }))
    fireEvent.click(await screen.findByRole('menuitem', { name: 'Check now' }))
    const unavailable = 'Could not be checked: Stripe could not be reached.'
    expect(await screen.findByText(unavailable)).toBeDefined()

    fireEvent.click(screen.getByRole('button', { name: 'Replace' }))
    fireEvent.change(await screen.findByLabelText(/^Value/), {
      target: { value: 'sk_test_generated_replacement' },
    })
    const save = screen.getByRole('button', { name: 'Save' })
    await waitFor(() => {
      expect(save.hasAttribute('disabled')).toBe(false)
    })
    fireEvent.click(save)

    await waitFor(() => {
      expect(screen.queryByText(unavailable)).toBeNull()
    })
  })

  it('should not draw the credentials for an account without the grant', async () => {
    stubCredentials([], [ credential({}) ])

    renderWithProviders(<App />, UrlTree.operatorCredentials)

    expect(
      await screen.findByText('You don\'t have access to the deployment\'s credentials.'),
    ).toBeDefined()
    expect(screen.queryByText('Stripe')).toBeNull()
  })
})
