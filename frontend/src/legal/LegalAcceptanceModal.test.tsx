// Copyright © 2026 Jalapeno Labs

// Core
import { describe, expect, it, vi } from 'vitest'

// User interface
import { LegalAcceptanceModal } from './LegalAcceptanceModal'

// Utility
import { render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { HTTPError } from 'ky'

// Misc
import { Harness, fakeApi, signedInUser } from './testing'

const PRIVACY = {
  key: 'privacy_notice',
  title: 'Privacy Notice',
  slug: 'privacy-notice',
  version: '2026-12-08T12:00:00Z',
}

const TERMS = {
  key: 'terms_and_conditions',
  title: 'Terms and Conditions',
  slug: 'terms-and-conditions',
  version: '2026-12-08T12:00:00Z',
}

/** A `409` as ky raises it, carrying the framework's error body. */
function outdatedError(): HTTPError {
  const response = new Response(JSON.stringify({ message: 'A newer version.', code: 'legal_version_outdated' }), {
    status: 409,
    headers: { 'content-type': 'application/json' },
  })
  const error = new HTTPError(response, new Request('http://localhost/account/legal/acceptances'), {} as never)
  Object.assign(error, { data: { message: 'A newer version.', code: 'legal_version_outdated' }})
  return error
}

describe('LegalAcceptanceModal', () => {
  it('should render nothing while there is nothing to accept', async () => {
    const api = fakeApi()
    render(<Harness api={api}><LegalAcceptanceModal /></Harness>)

    await waitFor(() => {
      expect(api.me).toHaveBeenCalled()
    })
    expect(screen.queryByRole('dialog')).toBeNull()
  })

  it('should hold the app until the pending documents are accepted, and accept the versions shown', async () => {
    const me = vi.fn()
      .mockResolvedValueOnce(signedInUser({ pendingLegalDocuments: [ TERMS, PRIVACY ]}))
      .mockResolvedValue(signedInUser())
    const acceptLegalDocuments = vi.fn().mockResolvedValue([])
    render(<Harness api={fakeApi({ me, acceptLegalDocuments })}><LegalAcceptanceModal /></Harness>)

    const dialog = await screen.findByRole('dialog')
    expect(dialog.textContent).toContain(
      'The Terms and Conditions and the Privacy Notice have changed, or you have not agreed to them yet.',
    )
    expect(screen.getByRole('link', { name: 'Privacy Notice' }).getAttribute('target')).toBe('_blank')
    expect(screen.queryByRole('button', { name: /close/i })).toBeNull()

    await userEvent.click(screen.getByRole('button', { name: 'I accept both' }))

    expect(acceptLegalDocuments).toHaveBeenCalledTimes(1)
    const accepted = acceptLegalDocuments.mock.calls[0][0]
    expect(accepted.map((acceptance: { document: string }) => acceptance.document))
      .toEqual([ 'terms_and_conditions', 'privacy_notice' ])
    expect(accepted[0].version).toBe('2026-12-08T12:00:00Z')
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull()
    })
  })

  it('should not close on Escape, because the server refuses everything else', async () => {
    const me = vi.fn().mockResolvedValue(signedInUser({ pendingLegalDocuments: [ PRIVACY ]}))
    render(<Harness api={fakeApi({ me })}><LegalAcceptanceModal /></Harness>)

    await screen.findByRole('dialog')
    await userEvent.keyboard('{Escape}')

    expect(screen.getByRole('dialog')).toBeTruthy()
    expect(screen.getByRole('button', { name: 'I accept' })).toBeTruthy()
  })

  it('should say so and ask again when a newer version was published meanwhile', async () => {
    const me = vi.fn().mockResolvedValue(signedInUser({ pendingLegalDocuments: [ PRIVACY ]}))
    const acceptLegalDocuments = vi.fn().mockRejectedValue(outdatedError())
    render(<Harness api={fakeApi({ me, acceptLegalDocuments })}><LegalAcceptanceModal /></Harness>)

    await userEvent.click(await screen.findByRole('button', { name: 'I accept' }))

    expect(await screen.findByRole('alert')).toBeTruthy()
    expect(screen.getByRole('alert').textContent).toContain('A newer version was just published')
    expect(me.mock.calls.length).toBeGreaterThan(1)
  })

  it('should sign out from the modal', async () => {
    const me = vi.fn().mockResolvedValue(signedInUser({ pendingLegalDocuments: [ PRIVACY ]}))
    const logout = vi.fn().mockResolvedValue(undefined)
    const onSignedOut = vi.fn()
    render(<Harness api={fakeApi({ me, logout })}><LegalAcceptanceModal onSignedOut={onSignedOut} /></Harness>)

    await userEvent.click(await screen.findByRole('button', { name: 'Sign out' }))

    expect(logout).toHaveBeenCalledTimes(1)
    await waitFor(() => {
      expect(onSignedOut).toHaveBeenCalledTimes(1)
    })
  })
})
