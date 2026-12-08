// Copyright © 2026 Jalapeno Labs

import type { AnubisApi } from '../api/createAnubisApi'
import type { LegalCatalogDocument, User } from '../api/types'
import type { ReactNode } from 'react'

// Core
import { vi } from 'vitest'

// User interface
import { HeroUIProvider } from '@heroui/react'

// Utility
import { SWRConfig } from 'swr'

// Misc
import { AnubisProvider } from '../react/AnubisProvider'

/** The catalog the legal tests render, shaped as `legal.generated.ts` writes it. */
export const DOCUMENTS: readonly LegalCatalogDocument[] = [
  {
    key: 'terms_and_conditions',
    title: 'Terms and Conditions',
    slug: 'terms-and-conditions',
    aliases: [ 'tos' ],
    summary: 'The agreement that governs your access to and use of our services.',
    version: '2026-12-07T00:00:00Z',
    requiresAcceptance: true,
  },
  {
    key: 'privacy_notice',
    title: 'Privacy Notice',
    slug: 'privacy-notice',
    aliases: [ 'privacy' ],
    summary: 'How and why we collect, use, and share your personal information.',
    version: '2026-12-07T00:00:00Z',
    requiresAcceptance: true,
  },
  {
    key: 'cookie_policy',
    title: 'Cookie Policy',
    slug: 'cookie-policy',
    aliases: [],
    summary: 'How we use cookies and similar technologies.',
    version: '2026-12-07T00:00:00Z',
    requiresAcceptance: false,
  },
]

/** A signed-in account, with whatever legal documents it still owes. */
export function signedInUser(overrides: Partial<User> = {}): User {
  return {
    id: 'a-user',
    email: 'reader@example.com',
    emailVerified: true,
    firstName: null,
    lastName: null,
    timeZone: 'UTC',
    locale: 'en-US',
    createdAt: '2026-12-01T00:00:00Z',
    avatarVersion: null,
    platformRoles: [],
    passwordChangeRequired: false,
    pendingLegalDocuments: [],
    ...overrides,
  }
}

/** A double for the parts of the client the legal components reach. */
export function fakeApi(overrides: Partial<AnubisApi> = {}): AnubisApi {
  return {
    me: vi.fn().mockResolvedValue(signedInUser()),
    logout: vi.fn().mockResolvedValue(undefined),
    acceptLegalDocuments: vi.fn().mockResolvedValue([]),
    recordCookieConsent: vi.fn().mockResolvedValue({ id: 'a-consent', createdAt: '2026-12-08T00:00:00Z' }),
    ...overrides,
  } as unknown as AnubisApi
}

type HarnessProps = {
  api: AnubisApi
  children: ReactNode
}

/** The providers every legal component sits under, with a fresh SWR cache. */
export function Harness(props: HarnessProps) {
  return <SWRConfig value={{ provider: () => new Map(), dedupingInterval: 0 }}>
    <AnubisProvider api={props.api}>
      <HeroUIProvider>{
        props.children
      }</HeroUIProvider>
    </AnubisProvider>
  </SWRConfig>
}
