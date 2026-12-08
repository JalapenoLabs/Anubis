// Copyright © 2026 Jalapeno Labs

import type { AnubisApi } from '../api/createAnubisApi'

// Core
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

// User interface
import { CookieBanner } from './CookieBanner'
import { CookieConsentProvider, useCookieConsent } from './CookieConsentProvider'
import { CookiePreferencesModal } from './CookiePreferencesModal'

// Utility
import { render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'

// Misc
import { DEFAULT_COOKIE_CONSENT_KEY } from './cookieConsentStorage'
import { Harness, fakeApi, signedInUser } from './testing'

const POLICY_VERSION = '2026-12-07T00:00:00Z'

/** Shows what a script loader would read, so a test can assert on consent. */
function ConsentProbe() {
  const consent = useCookieConsent()
  return <p data-testid='probe'>{
    `analytics:${consent.allows('analytics')} marketing:${consent.allows('marketing')}`
  }</p>
}

function renderConsent(api: AnubisApi, policyVersion: string | null = POLICY_VERSION) {
  return render(
    <Harness api={api}>
      <CookieConsentProvider policyVersion={policyVersion} categories={[ 'analytics', 'marketing' ]}>
        <ConsentProbe />
        <CookieBanner policyHref='/legal/cookie-policy' />
        <CookiePreferencesModal />
      </CookieConsentProvider>
    </Harness>,
  )
}

function storedDecision() {
  const raw = window.localStorage.getItem(DEFAULT_COOKIE_CONSENT_KEY)
  return raw
    ? JSON.parse(raw)
    : null
}

/** Signed out: the current user reads as nobody. */
function signedOutApi(overrides: Partial<AnubisApi> = {}) {
  return fakeApi({
    me: vi.fn().mockResolvedValue(null),
    ...overrides,
  })
}

describe('CookieConsentProvider and CookieBanner', () => {
  beforeEach(() => {
    window.localStorage.clear()
  })

  afterEach(() => {
    vi.unstubAllGlobals()
  })

  it('should ask until there is a decision, and allow nothing before it', async () => {
    renderConsent(signedOutApi())

    expect(await screen.findByRole('region', { name: 'Cookie consent' })).toBeTruthy()
    expect(screen.getByTestId('probe').textContent).toBe('analytics:false marketing:false')
  })

  it('should store "accept all" with the moment it was made, and stop asking', async () => {
    renderConsent(signedOutApi())

    await userEvent.click(await screen.findByRole('button', { name: 'Accept all' }))

    expect(screen.queryByRole('region', { name: 'Cookie consent' })).toBeNull()
    expect(screen.getByTestId('probe').textContent).toBe('analytics:true marketing:true')
    const stored = storedDecision()
    expect(stored.decision).toBe('accept_all')
    expect(stored.policyVersion).toBe(POLICY_VERSION)
    expect(Number.isNaN(Date.parse(stored.decidedAt))).toBe(false)
    expect(stored.recordedAt).toBeNull()
  })

  it('should make rejecting as final as accepting', async () => {
    renderConsent(signedOutApi())

    await userEvent.click(await screen.findByRole('button', { name: 'Reject all' }))

    expect(screen.queryByRole('region', { name: 'Cookie consent' })).toBeNull()
    expect(screen.getByTestId('probe').textContent).toBe('analytics:false marketing:false')
    expect(storedDecision().decision).toBe('reject_all')
  })

  it('should save a choice made category by category', async () => {
    renderConsent(signedOutApi())

    await userEvent.click(await screen.findByRole('button', { name: 'Manage preferences' }))
    await userEvent.click(await screen.findByRole('switch', { name: 'analytics' }))
    await userEvent.click(screen.getByRole('button', { name: 'Save preferences' }))

    await waitFor(() => {
      expect(screen.getByTestId('probe').textContent).toBe('analytics:true marketing:false')
    })
    expect(storedDecision().decision).toBe('custom')
  })

  it('should ask again when the cookie policy has a newer version', async () => {
    window.localStorage.setItem(DEFAULT_COOKIE_CONSENT_KEY, JSON.stringify({
      decision: 'accept_all',
      categories: { analytics: true, marketing: true },
      policyVersion: '2026-01-01T00:00:00Z',
      decidedAt: '2026-01-02T00:00:00Z',
      userAgent: 'a browser',
      recordedAt: null,
    }))

    renderConsent(signedOutApi())

    expect(await screen.findByRole('region', { name: 'Cookie consent' })).toBeTruthy()
    expect(screen.getByTestId('probe').textContent).toBe('analytics:false marketing:false')
  })

  it('should ask again when the stored decision is unreadable, never assume consent', async () => {
    window.localStorage.setItem(DEFAULT_COOKIE_CONSENT_KEY, '{"decision":"accept_all"')

    renderConsent(signedOutApi())

    expect(await screen.findByRole('region', { name: 'Cookie consent' })).toBeTruthy()
  })

  it('should keep marketing off on "accept all" when the browser sends Global Privacy Control', async () => {
    vi.stubGlobal('navigator', { ...navigator, globalPrivacyControl: true, userAgent: 'a browser' })
    renderConsent(signedOutApi())

    await userEvent.click(await screen.findByRole('button', { name: 'Accept all' }))

    expect(screen.getByTestId('probe').textContent).toBe('analytics:true marketing:false')
    expect(storedDecision().decision).toBe('custom')
  })

  it('should tie the decision to the account once there is one', async () => {
    const recordCookieConsent = vi.fn().mockResolvedValue({
      id: 'a-consent',
      createdAt: '2026-12-08T17:00:00Z',
    })
    renderConsent(fakeApi({ recordCookieConsent }))

    await userEvent.click(await screen.findByRole('button', { name: 'Accept all' }))

    await waitFor(() => {
      expect(recordCookieConsent).toHaveBeenCalledTimes(1)
    })
    expect(recordCookieConsent.mock.calls[0][0]).toMatchObject({
      decision: 'accept_all',
      categories: { analytics: true, marketing: true },
      policyVersion: POLICY_VERSION,
    })
    await waitFor(() => {
      expect(storedDecision().recordedAt).toBe('2026-12-08T17:00:00Z')
    })
    expect(storedDecision().recordedFor).toBe('a-user')
  })

  it('should record a decision again for a different account on the same browser', async () => {
    window.localStorage.setItem(DEFAULT_COOKIE_CONSENT_KEY, JSON.stringify({
      decision: 'reject_all',
      categories: { analytics: false, marketing: false },
      policyVersion: POLICY_VERSION,
      decidedAt: '2026-12-08T10:00:00Z',
      userAgent: 'a browser',
      recordedAt: '2026-12-08T10:00:01Z',
      recordedFor: 'someone-else',
    }))
    const recordCookieConsent = vi.fn().mockResolvedValue({ id: 'a-consent', createdAt: '2026-12-08T17:00:00Z' })

    renderConsent(fakeApi({ recordCookieConsent }))

    await waitFor(() => {
      expect(recordCookieConsent).toHaveBeenCalledTimes(1)
    })
    await waitFor(() => {
      expect(storedDecision().recordedFor).toBe('a-user')
    })
  })

  it('should not record a decision twice for the same account', async () => {
    window.localStorage.setItem(DEFAULT_COOKIE_CONSENT_KEY, JSON.stringify({
      decision: 'reject_all',
      categories: { analytics: false, marketing: false },
      policyVersion: POLICY_VERSION,
      decidedAt: '2026-12-08T10:00:00Z',
      userAgent: 'a browser',
      recordedAt: '2026-12-08T10:00:01Z',
      recordedFor: 'a-user',
    }))
    const me = vi.fn().mockResolvedValue(signedInUser())
    const recordCookieConsent = vi.fn()

    renderConsent(fakeApi({ me, recordCookieConsent }))

    await waitFor(() => {
      expect(me).toHaveBeenCalled()
    })
    expect(recordCookieConsent).not.toHaveBeenCalled()
  })

  it('should ask nothing in an application without a cookie policy', async () => {
    renderConsent(signedOutApi(), null)

    await waitFor(() => {
      expect(screen.getByTestId('probe')).toBeTruthy()
    })
    expect(screen.queryByRole('region', { name: 'Cookie consent' })).toBeNull()
  })
})
