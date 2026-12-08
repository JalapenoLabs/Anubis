// Copyright © 2026 Jalapeno Labs

// UI
import { SignUpPage } from './SignUpPage'

// Utility
import { afterEach, describe, expect, it, vi } from 'vitest'
import { screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'

// Misc
import { LegalDocuments } from '../../legal.generated'
import { renderWithProviders } from '../../testing/harness'

/**
 * Answers `/auth/me` as signed out and records the registration it is sent.
 *
 * The registration answers 400 on purpose: the page stays put, and the test
 * reads the body the browser sent.
 */
function stubRegistration() {
  const registrations: unknown[] = []
  vi.stubGlobal('fetch', async (input: Request | string | URL) => {
    const request = input instanceof Request
      ? input
      : new Request(new URL(String(input), 'http://localhost'))
    const { pathname } = new URL(request.url, 'http://localhost')

    if (pathname === '/auth/register') {
      registrations.push(await request.json())
      return new Response(JSON.stringify({ message: 'Recorded.' }), {
        status: 400,
        headers: { 'content-type': 'application/json' },
      })
    }
    return new Response('{}', { status: 401, headers: { 'content-type': 'application/json' }})
  })
  return registrations
}

async function fillCredentials() {
  await userEvent.type(screen.getByLabelText('Email'), 'new.person@example.com')
  await userEvent.type(screen.getByLabelText('Password'), 'correct horse battery')
}

describe('SignUpPage', () => {
  afterEach(() => {
    vi.restoreAllMocks()
  })

  it('should keep sign-up closed until the person agrees to the legal documents', async () => {
    stubRegistration()
    renderWithProviders(<SignUpPage />, '/sign-up')

    await fillCredentials()

    const createAccount = screen.getByRole('button', { name: 'Create account' })
    expect(createAccount.hasAttribute('disabled')).toBe(true)

    await userEvent.click(screen.getByRole('switch'))

    await waitFor(() => {
      expect(createAccount.hasAttribute('disabled')).toBe(false)
    })
  })

  it('should send an acceptance of each required document, at its version, when the switch turned on', async () => {
    const registrations = stubRegistration()
    renderWithProviders(<SignUpPage />, '/sign-up')

    await fillCredentials()
    const switchedOnAt = Date.now()
    await userEvent.click(screen.getByRole('switch'))
    await userEvent.click(screen.getByRole('button', { name: 'Create account' }))

    await waitFor(() => {
      expect(registrations).toHaveLength(1)
    })
    const sent = registrations[0] as { legal_acceptances: { document: string, version: string, accepted_at: string }[] }
    const required = LegalDocuments.filter((document) => document.requiresAcceptance)
    expect(sent.legal_acceptances.map((acceptance) => acceptance.document))
      .toEqual(required.map((document) => document.key))
    expect(sent.legal_acceptances.map((acceptance) => acceptance.version))
      .toEqual(required.map((document) => document.version))
    for (const acceptance of sent.legal_acceptances) {
      expect(Date.parse(acceptance.accepted_at)).toBeGreaterThanOrEqual(switchedOnAt - 1_000)
    }
  })

  it('should open a document from the switch without agreeing to it', async () => {
    stubRegistration()
    const open = vi.spyOn(window, 'open').mockReturnValue(null)
    renderWithProviders(<SignUpPage />, '/sign-up')

    // Scoped to the switch: the site footer links the same document.
    const agreement = screen.getByRole('switch').closest('label')
    expect(agreement).not.toBeNull()
    const terms = within(agreement as HTMLElement).getByRole('link', { name: 'Terms and Conditions' })
    expect(terms.getAttribute('href')).toBe('/legal/terms-and-conditions')
    await userEvent.click(terms)

    expect((screen.getByRole('switch') as HTMLInputElement).checked).toBe(false)
    expect(open).toHaveBeenCalledWith('/legal/terms-and-conditions', '_blank', 'noopener,noreferrer')
  })
})
