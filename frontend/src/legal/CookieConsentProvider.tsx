// Copyright © 2026 Jalapeno Labs

import type { CookieDecision } from '../api/types'
import type { StoredCookieConsent } from './cookieConsentStorage'
import type { ReactNode } from 'react'

// Core
import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState } from 'react'

// Misc
import { useAnubisApi } from '../react/AnubisProvider'
import { useCurrentUser } from '../react/useCurrentUser'
import {
  DEFAULT_COOKIE_CONSENT_KEY,
  hasGlobalPrivacyControl,
  isCurrentDecision,
  readCookieConsent,
  writeCookieConsent,
} from './cookieConsentStorage'

type Props = {
  /**
   * The cookie policy's current version, or null when the application asks
   * for no cookie consent. A decision made under an older version is asked for
   * again.
   */
  policyVersion: string | null
  /** The categories beyond the strictly necessary: `CookieCategories` from `legal.generated.ts`. */
  categories: readonly string[]
  /**
   * Categories Global Privacy Control keeps off, even on "Accept all".
   *
   * The signal is a legally binding opt-out of selling and sharing in several
   * US states, so a browser that sends it never has these turned on by the
   * banner's broadest button. Defaults to `marketing`.
   */
  globalPrivacyControlCategories?: readonly string[]
  /** The `localStorage` key the decision lives under. */
  storageKey?: string
  children: ReactNode
}

type CookieConsentContextValue = {
  /** Whether the application asks for cookie consent at all. */
  isEnabled: boolean
  /** The categories beyond the strictly necessary, in catalog order. */
  categories: readonly string[]
  /** The decision in force, or null when there is none for the current policy. */
  consent: StoredCookieConsent | null
  /** Whether the banner should ask: consent is enabled and nothing current answers. */
  needsDecision: boolean
  /** Whether scripts and cookies of `category` may load. Always false without a decision. */
  allows: (category: string) => boolean
  acceptAll: () => void
  rejectAll: () => void
  /** Saves a category-by-category decision from the preferences. */
  save: (categories: Readonly<Record<string, boolean>>) => void
  isPreferencesOpen: boolean
  openPreferences: () => void
  closePreferences: () => void
}

const CookieConsentContext = createContext<CookieConsentContextValue | null>(null)

/** GPC opts out of selling and sharing, which is what marketing cookies do. */
const DEFAULT_GPC_CATEGORIES: readonly string[] = [ 'marketing' ]

/**
 * Holds the visitor's cookie decision, and ties it to their account.
 *
 * The decision lives in `localStorage` with the moment it was made, because a
 * visitor chooses before they have an account. The first time the browser
 * has a session, the provider sends the stored decision to the server, which
 * records it against the account with the request's address and browser; a
 * decision made while signed in is sent at once. A decision whose upload
 * failed goes up on the next page load.
 *
 * Mount it under `AnubisProvider`, around everything that loads a script a
 * category governs, and read `useCookieConsent().allows(category)` before
 * loading any of them. The banner only asks; this is what keeps a rejected
 * script from running.
 */
export function CookieConsentProvider(props: Props) {
  const storageKey = props.storageKey ?? DEFAULT_COOKIE_CONSENT_KEY
  const gpcCategories = props.globalPrivacyControlCategories ?? DEFAULT_GPC_CATEGORIES

  const [ stored, setStored ] = useState<StoredCookieConsent | null>(() => readCookieConsent(storageKey))
  const [ isPreferencesOpen, setIsPreferencesOpen ] = useState(false)

  const isEnabled = props.policyVersion !== null
  const consent = props.policyVersion && isCurrentDecision(stored, props.policyVersion)
    ? stored
    : null

  const decide = useCallback((decision: CookieDecision, categories: Readonly<Record<string, boolean>>) => {
    if (!props.policyVersion) {
      console.debug('A cookie decision was made in an application that asks for none')
      return
    }
    const next: StoredCookieConsent = {
      decision,
      categories,
      policyVersion: props.policyVersion,
      decidedAt: new Date().toISOString(),
      userAgent: navigator.userAgent,
      recordedAt: null,
      recordedFor: null,
    }
    writeCookieConsent(storageKey, next)
    setStored(next)
    setIsPreferencesOpen(false)
  }, [ props.policyVersion, storageKey ])

  const acceptAll = useCallback(() => {
    const optedOut = hasGlobalPrivacyControl()
      ? gpcCategories
      : []
    const categories: Record<string, boolean> = {}
    for (const category of props.categories) {
      categories[category] = !optedOut.includes(category)
    }
    const decision: CookieDecision = Object.values(categories).every(Boolean)
      ? 'accept_all'
      : 'custom'
    decide(decision, categories)
  }, [ decide, gpcCategories, props.categories ])

  const rejectAll = useCallback(() => {
    const categories: Record<string, boolean> = {}
    for (const category of props.categories) {
      categories[category] = false
    }
    decide('reject_all', categories)
  }, [ decide, props.categories ])

  const save = useCallback((categories: Readonly<Record<string, boolean>>) => {
    decide('custom', categories)
  }, [ decide ])

  const onRecorded = useCallback((recorded: StoredCookieConsent) => {
    writeCookieConsent(storageKey, recorded)
    setStored(recorded)
  }, [ storageKey ])

  const value = useMemo<CookieConsentContextValue>(() => ({
    isEnabled,
    categories: props.categories,
    consent,
    needsDecision: isEnabled && !consent,
    allows: (category: string) => consent?.categories[category] === true,
    acceptAll,
    rejectAll,
    save,
    isPreferencesOpen,
    openPreferences: () => setIsPreferencesOpen(true),
    closePreferences: () => setIsPreferencesOpen(false),
  }), [ acceptAll, consent, isEnabled, isPreferencesOpen, props.categories, rejectAll, save ])

  return <CookieConsentContext.Provider value={value}>
    {/* Only a decision needs to know who is signed in */}
    { consent
      ? <ConsentRecorder consent={consent} onRecorded={onRecorded} />
      : null
    }
    { props.children }
  </CookieConsentContext.Provider>
}

type ConsentRecorderProps = {
  consent: StoredCookieConsent
  onRecorded: (recorded: StoredCookieConsent) => void
}

/**
 * Sends the decision to the server for whoever is signed in, unless it was
 * already recorded for them; see the provider's docs.
 */
function ConsentRecorder(props: ConsentRecorderProps) {
  const api = useAnubisApi()
  const { user } = useCurrentUser()
  const isRecording = useRef(false)
  const { consent, onRecorded } = props

  useEffect(() => {
    if (!user || consent.recordedFor === user.id || isRecording.current) {
      return
    }
    isRecording.current = true
    api.recordCookieConsent(consent)
      .then((recorded) => onRecorded({
        ...consent,
        recordedAt: recorded.createdAt,
        recordedFor: user.id,
      }))
      .catch((error: unknown) => {
        // Left unrecorded, so the next page load tries again.
        console.warn('Recording the cookie decision against the account failed', error)
      })
      .finally(() => {
        isRecording.current = false
      })
  }, [ api, consent, onRecorded, user ])

  return null
}

/**
 * The visitor's cookie decision and the actions that change it.
 *
 * Load a category's scripts only once `allows(category)` is true.
 *
 * @throws when no `CookieConsentProvider` is mounted above the caller.
 */
export function useCookieConsent(): CookieConsentContextValue {
  const context = useContext(CookieConsentContext)
  if (!context) {
    throw new Error('useCookieConsent needs a CookieConsentProvider above it')
  }
  return context
}

/** The same as `useCookieConsent`, or null when no provider is mounted. */
export function useOptionalCookieConsent(): CookieConsentContextValue | null {
  return useContext(CookieConsentContext)
}

export type CookieConsentState = CookieConsentContextValue
