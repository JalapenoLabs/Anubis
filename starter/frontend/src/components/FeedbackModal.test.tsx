// Copyright © 2026 Jalapeno Labs

// UI
import { FeedbackModal } from './FeedbackModal'

// Utility
import { afterEach, describe, expect, it, vi } from 'vitest'
import { screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'

// Misc
import { renderWithProviders } from '../testing/harness'

type Recorded = {
  method: string
  pathname: string
  body: unknown
}

/** Answers the report with `status` and records what was sent. */
function stubReports(status: number, answer: unknown) {
  const sent: Recorded[] = []
  vi.stubGlobal('fetch', async (input: Request | string | URL) => {
    const request = input instanceof Request
      ? input
      : new Request(String(input))
    const { pathname } = new URL(request.url, 'http://localhost')
    const text = await request.text()
    sent.push({
      method: request.method,
      pathname,
      body: text
        ? JSON.parse(text)
        : null,
    })
    return Response.json(answer, { status })
  })
  return sent
}

describe('FeedbackModal', () => {
  afterEach(() => {
    window.sessionStorage.clear()
  })

  it('should send a bug report with the page it was written on, and say thank you', async () => {
    const sent = stubReports(202, { id: 'report-1' })
    renderWithProviders(<FeedbackModal isOpen onClose={vi.fn()} />, '/settings/profile?tab=security')

    const send = screen.getByRole('button', { name: 'Send' })
    expect(send.hasAttribute('disabled')).toBe(true)

    await userEvent.click(screen.getByLabelText('Report a bug'))
    await userEvent.type(screen.getByLabelText('What went wrong?'), 'Saving does nothing.')
    await userEvent.click(send)

    expect(await screen.findByText('Thank you. The team has your report.')).toBeTruthy()
    expect(sent).toEqual([{
      method: 'POST',
      pathname: '/reporting/user-reports',
      body: {
        kind: 'bug',
        message: 'Saving does nothing.',
        page: '/settings/profile',
        version: 'development',
      },
    }])
    expect(window.sessionStorage.getItem('anubis-starter:feedback-draft')).toBeNull()
  })

  it('should send someone whose session ended to sign in again, keeping the draft', async () => {
    stubReports(400, { message: 'Complete the check that you are a person.', code: 'turnstile_required' })
    renderWithProviders(<FeedbackModal isOpen onClose={vi.fn()} />, '/settings/profile')

    await userEvent.type(screen.getByLabelText('What\'s on your mind?'), 'Dark mode, please.')
    await userEvent.click(screen.getByRole('button', { name: 'Send' }))

    const signIn = await screen.findByRole('link', { name: 'Sign in again' })
    expect(signIn.getAttribute('href')).toBe('/sign-in?next=%2Fsettings%2Fprofile')
    expect(screen.queryByText('Complete the check that you are a person.')).toBeNull()
    expect(window.sessionStorage.getItem('anubis-starter:feedback-draft')).toContain('Dark mode, please.')
  })

  it('should keep a draft that was not sent, and show why it was refused', async () => {
    stubReports(429, { message: 'Too many requests. Try again in 6 minutes.' })
    renderWithProviders(<FeedbackModal isOpen onClose={vi.fn()} />)

    await userEvent.type(screen.getByLabelText('What\'s on your mind?'), 'More regions, please.')
    await userEvent.click(screen.getByRole('button', { name: 'Send' }))

    expect(await screen.findByText('Too many requests. Try again in 6 minutes.')).toBeTruthy()
    await waitFor(() => {
      expect(JSON.parse(window.sessionStorage.getItem('anubis-starter:feedback-draft') ?? '{}')).toEqual({
        kind: 'feedback',
        message: 'More regions, please.',
      })
    })
  })
})
