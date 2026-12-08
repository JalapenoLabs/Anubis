// Copyright © 2026 Jalapeno Labs

import type { CookieConsentRecord } from '../api/types'

/** Where the decision lives in `localStorage`, unless the application names another key. */
export const DEFAULT_COOKIE_CONSENT_KEY = 'anubis.cookieConsent'

/**
 * A cookie decision as the browser keeps it: the decision itself, the browser
 * that made it, and whether the server has recorded it against an account.
 */
export type StoredCookieConsent = CookieConsentRecord & {
  userAgent: string
  /**
   * When the server recorded the decision against the signed-in account, or
   * null until it has. A decision made signed out waits here for the first
   * session, which is what ties it to the account retroactively.
   */
  recordedAt: string | null
  /**
   * The id of the account it was recorded against, so a second person signing
   * in on the same browser has the decision recorded against theirs too.
   */
  recordedFor: string | null
}

/**
 * Reads the stored decision, or null when there is none or it is unreadable.
 *
 * Storage can refuse (a private window, a blocked origin) and a stored value
 * can be anything another script wrote, so both read as "no decision", which
 * shows the banner again rather than assuming consent.
 */
export function readCookieConsent(storageKey: string): StoredCookieConsent | null {
  let raw: string | null = null
  try {
    raw = window.localStorage.getItem(storageKey)
  }
  catch (error) {
    console.debug('Reading the cookie decision from localStorage failed', error)
    return null
  }
  if (!raw) {
    return null
  }

  try {
    const parsed: unknown = JSON.parse(raw)
    if (isStoredCookieConsent(parsed)) {
      // A decision stored before `recordedFor` existed names no account.
      return {
        ...parsed,
        recordedFor: parsed.recordedFor ?? null,
      }
    }
    console.debug('The stored cookie decision has an unexpected shape; asking again', parsed)
  }
  catch (error) {
    console.debug('The stored cookie decision is not JSON; asking again', error)
  }
  return null
}

/** Writes the decision, logging rather than throwing when storage refuses. */
export function writeCookieConsent(storageKey: string, consent: StoredCookieConsent) {
  try {
    window.localStorage.setItem(storageKey, JSON.stringify(consent))
  }
  catch (error) {
    console.debug('Saving the cookie decision to localStorage failed; it lasts this page only', error)
  }
}

function isStoredCookieConsent(value: unknown): value is StoredCookieConsent {
  if (typeof value !== 'object' || value === null) {
    return false
  }
  if (!('decision' in value) || !('categories' in value) || !('policyVersion' in value)) {
    return false
  }
  if (!('decidedAt' in value) || !('recordedAt' in value)) {
    return false
  }
  return [ 'accept_all', 'reject_all', 'custom' ].includes(String(value.decision))
    && typeof value.categories === 'object' && value.categories !== null
    && typeof value.policyVersion === 'string'
    && typeof value.decidedAt === 'string'
    && (value.recordedAt === null || typeof value.recordedAt === 'string')
}

/**
 * Whether a stored decision still answers for the policy in force.
 *
 * A decision made under an older cookie policy does not cover a newer one, so
 * the banner asks again. Versions are compared as instants.
 */
export function isCurrentDecision(consent: StoredCookieConsent | null, policyVersion: string): boolean {
  if (!consent) {
    return false
  }
  return new Date(consent.policyVersion).getTime() >= new Date(policyVersion).getTime()
}

/** Whether the browser sends Global Privacy Control, the legally binding opt-out signal. */
export function hasGlobalPrivacyControl(): boolean {
  if (typeof navigator === 'undefined') {
    return false
  }
  return 'globalPrivacyControl' in navigator && navigator.globalPrivacyControl === true
}
