// Copyright © 2026 Jalapeno Labs

// Core
import { useLocation } from 'react-router'

// UI
import { App } from '../../App'

// Utility
import { describe, expect, it } from 'vitest'
import { screen, waitFor, within } from '@testing-library/react'

// Misc
import { renderWithProviders, stubFetch } from '../../testing/harness'

/** Renders the router's current location, so a redirect can be asserted on. */
function LocationProbe() {
  const location = useLocation()

  return <output data-testid='location'>{
    location.pathname
  }</output>
}

function renderAt(path: string) {
  stubFetch({
    '/auth/me': { status: 401 },
  })
  renderWithProviders(
    <>
      <LocationProbe />
      <App />
    </>,
    path,
  )
}

describe('the legal pages', () => {
  it('should show a document to a signed-out visitor, with the site footer', async () => {
    renderAt('/legal/privacy-notice')

    expect(await screen.findByRole('heading', { level: 1, name: 'Privacy Notice' })).toBeDefined()
    expect(screen.getByText(/^Last updated /)).toBeDefined()

    const footer = screen.getByRole('contentinfo')
    expect(within(footer).getByRole('link', { name: 'Terms and Conditions' }).getAttribute('href'))
      .toBe('/legal/terms-and-conditions')
  })

  it('should list every document in the directory', async () => {
    renderAt('/legal')

    expect(await screen.findByRole('heading', { level: 1, name: 'Policies' })).toBeDefined()
    expect(screen.getAllByRole('link', { name: 'Cookie Policy' }).length).toBeGreaterThan(0)
  })

  it('should send a short or misspelled address to the full one', async () => {
    for (const [ from, to ] of [
      [ '/tos', '/legal/terms-and-conditions' ],
      [ '/legal/tos', '/legal/terms-and-conditions' ],
      [ '/privacy-policy', '/legal/privacy-notice' ],
      [ '/policies', '/legal' ],
    ]) {
      const { unmount } = renderWithProviders(
        <>
          <LocationProbe />
          <App />
        </>,
        from,
      )
      await waitFor(() => {
        expect(screen.getByTestId('location').textContent).toBe(to)
      })
      unmount()
    }
  })

  it('should send an address that names no document to the directory', async () => {
    renderAt('/legal/no-such-document')

    await waitFor(() => {
      expect(screen.getByTestId('location').textContent).toBe('/legal')
    })
  })
})

describe('the acceptance modal', () => {
  const pendingUser = {
    user: {
      id: 'a-user',
      email: 'reader@example.com',
      email_verified: true,
      first_name: null,
      last_name: null,
      time_zone: 'UTC',
      locale: 'en-US',
      created_at: '2026-12-01T00:00:00Z',
      avatar_version: null,
      platform_roles: [],
      password_change_required: false,
      pending_legal_documents: [
        {
          key: 'privacy_notice',
          title: 'Privacy Notice',
          slug: 'privacy-notice',
          version: '2026-12-08T12:00:00Z',
        },
      ],
    },
  }

  it('should never cover the documents it asks a held account to read', async () => {
    stubFetch({ '/auth/me': { status: 200, body: pendingUser }})
    renderWithProviders(<App />, '/legal/privacy-notice')

    expect(await screen.findByRole('heading', { level: 1, name: 'Privacy Notice' })).toBeDefined()
    expect(screen.queryByRole('dialog', { name: 'Please read these before carrying on' })).toBeNull()
  })

  it('should hold the app everywhere else', async () => {
    stubFetch({ '/auth/me': { status: 200, body: pendingUser }})
    renderWithProviders(<App />, '/verify-email')

    expect(await screen.findByRole('dialog', { name: 'Please read these before carrying on' })).toBeDefined()
  })
})
