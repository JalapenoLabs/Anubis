// Copyright © 2026 Jalapeno Labs

import type { User } from '@jalapenolabs/anubis'

// UI
import { AppShell } from './AppShell'

// Utility
import { beforeEach, describe, expect, it } from 'vitest'
import { screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'

// Misc
import { TeamProvider } from '../context/TeamProvider'
import { renderWithProviders, stubFetch } from '../testing/harness'

const USER: User = {
  id: 'user-1',
  email: 'ada@example.com',
  emailVerified: true,
  firstName: 'Ada',
  lastName: 'Lovelace',
  timeZone: 'America/Denver',
  locale: 'en-US',
  createdAt: '2026-01-01T00:00:00Z',
  avatarVersion: null,
  platformRoles: [],
  passwordChangeRequired: false,
  pendingLegalDocuments: [],
}

/** What a plain member may do; the shell draws the same links for any role. */
const MEMBER_ACCESS = {
  roles: [],
  permissions: [],
  rank: 0,
  is_administrator: false,
}

/** Renders the shell with one organization, one team, and an empty inbox. */
function renderShell() {
  stubFetch({
    '/auth/me': {
      status: 200,
      body: { user: USER },
    },
    '/tenancy/memberships': {
      status: 200,
      body: {
        organizations: [{
          id: 'organization-1',
          name: 'Analytical Engines',
          is_member: true,
          access: MEMBER_ACCESS,
          teams: [{
            id: 'team-1',
            name: 'Difference Engine',
            access: MEMBER_ACCESS,
          }],
        }],
      },
    },
    '/account/notifications': {
      status: 200,
      body: {
        notifications: [],
        unread: 0,
        page: 1,
        limit: 10,
        total_items: 0,
        total_pages: 0,
      },
    },
  })

  return renderWithProviders(
    <TeamProvider>
      <AppShell user={USER}>
        <p>The page</p>
      </AppShell>
    </TeamProvider>,
  )
}

describe('AppShell', () => {
  beforeEach(() => {
    window.localStorage.clear()
  })

  it('should collapse the page links into a menu fed by the same list', async () => {
    const user = userEvent.setup()
    renderShell()

    // The team-scoped entries need memberships, so the list is only complete
    // once they arrive.
    await waitFor(() => {
      expect(screen.getAllByRole('link', { name: 'Developers' })).toHaveLength(1)
    })

    // Closed, every entry is in the bar exactly once.
    expect(screen.getAllByRole('link', { name: 'Creative Concepts' })).toHaveLength(1)
    expect(screen.getAllByRole('link', { name: 'Team' })).toHaveLength(1)

    await user.click(screen.getByRole('button', { name: 'Open the navigation menu' }))

    // Open, every entry is in the bar and in the menu: one list, two surfaces.
    await waitFor(() => {
      expect(screen.getAllByRole('link', { name: 'Creative Concepts' })).toHaveLength(2)
    })
    expect(screen.getAllByRole('link', { name: 'Developers' })).toHaveLength(2)
    expect(screen.getAllByRole('link', { name: 'Team' })).toHaveLength(2)

    const menu = document.querySelector('ul[data-open="true"]')
    expect(menu).not.toBeNull()
    expect(menu?.textContent).toContain('Creative Concepts')
  })

  it('should close the menu when an entry in it is followed', async () => {
    const user = userEvent.setup()
    renderShell()

    await user.click(screen.getByRole('button', { name: 'Open the navigation menu' }))
    await waitFor(() => {
      expect(screen.getAllByRole('link', { name: 'Creative Concepts' })).toHaveLength(2)
    })

    // The second is the menu's copy; the first stays in the bar.
    const links = screen.getAllByRole('link', { name: 'Creative Concepts' })
    await user.click(links[1])

    await waitFor(() => {
      expect(screen.getAllByRole('link', { name: 'Creative Concepts' })).toHaveLength(1)
    })
  })

  it('should place the menu links directly after the bar, ahead of the page', async () => {
    const user = userEvent.setup()
    renderShell()

    await user.click(screen.getByRole('button', { name: 'Open the navigation menu' }))
    await waitFor(() => {
      expect(screen.getAllByRole('link', { name: 'Creative Concepts' })).toHaveLength(2)
    })

    // Tab and a screen reader both walk the document in order, so the links
    // the menu shows must come before the page it covers, not after it.
    const [ , menuLink ] = screen.getAllByRole('link', { name: 'Creative Concepts' })
    const accountMenu = screen.getByRole('button', { name: 'Account menu' })
    const page = screen.getByRole('main')
    expect(accountMenu.compareDocumentPosition(menuLink) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
    expect(menuLink.compareDocumentPosition(page) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
  })

  it('should close the menu on Escape', async () => {
    const user = userEvent.setup()
    renderShell()

    await user.click(screen.getByRole('button', { name: 'Open the navigation menu' }))
    await waitFor(() => {
      expect(screen.getAllByRole('link', { name: 'Creative Concepts' })).toHaveLength(2)
    })

    await user.keyboard('{Escape}')

    await waitFor(() => {
      expect(screen.getAllByRole('link', { name: 'Creative Concepts' })).toHaveLength(1)
    })
    expect(screen.getByRole('button', { name: 'Open the navigation menu' })).toBeDefined()
  })

  it('should keep notifications and the account menu in the bar', async () => {
    const user = userEvent.setup()
    renderShell()

    // Both are reachable with the menu closed, which is the state a phone
    // opens the app in.
    expect(screen.getByRole('button', { name: 'Notifications' })).toBeDefined()
    expect(screen.getByRole('button', { name: 'Account menu' })).toBeDefined()

    await user.click(screen.getByRole('button', { name: 'Open the navigation menu' }))

    // Opening the menu does not take either of them away.
    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Close the navigation menu' })).toBeDefined()
    })
    expect(screen.getByRole('button', { name: 'Notifications' })).toBeDefined()
    expect(screen.getByRole('button', { name: 'Account menu' })).toBeDefined()
  })
})
